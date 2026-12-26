use crate::gfx::{Canvas, Image, Surface};
use crate::web::css::{
    parse_color, BackgroundImage, BgPos, BgRepeat, BgSize, Color, ComputedStyle, GradientStop,
    ObjectFit, Overflow, Position, SizeVal, TextDeco, Visibility,
};
use crate::web::dom::{CanvasBuffer, NodeId};
use crate::web::font::WebFontRegistry;
use crate::web::layout::{
    collect_stacking_layers, is_promoted_child, is_scrollable_style, sticky_delta_in_port,
    text_run_sel_span, BoxKind, FindMatch, LayoutBox, Mat2D, RectF, TextMetrics, TextSel,
};
use crate::web::os_d2d::{
    draw_linear_gradient_bgra, draw_radial_gradient_bgra, draw_rounded_shadow_bgra, rasterize_svg,
    DWriteTextMeasurer,
};
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::OnceLock;
use windows::core::HSTRING;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, DrawTextW, EnumFontFamiliesExW,
    SelectObject, SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOCLIP, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_TOP, DT_VCENTER,
    DT_WORDBREAK, HALFTONE, HDC, HFONT, LOGFONTW, OUT_DEFAULT_PRECIS, SRCCOPY, TEXTMETRICW,
    TRANSPARENT,
};

const MAX_D2D_DIM: u32 = 2048;
const MAX_RASTER_CACHE: usize = 256;
const MAX_RASTER_CACHE_BYTES: usize = 24 * 1024 * 1024;
const MAX_FONT_PX: f32 = 256.0;
const MAX_PAINT_DEPTH: usize = 64;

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
    let key = (face, font_px.round().clamp(8.0, MAX_FONT_PX) as u16, w, italic);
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
        bold: bool,
        italic: bool,
        mono: bool,
        families: &[String],
    ) -> (f32, f32) {
        let fc = self.cached;
        let (w, h) = measure_with_gdi(
            fc.scratch_dc,
            &fc.webfonts,
            &fc.measure_fonts,
            text,
            font_px,
            if bold { 700 } else { 400 },
            italic,
            mono,
            families,
        );
        if w > 0.0 || text.is_empty() {
            return (w, h);
        }
        if let Some(ref dw) = fc.dw {
            return dw.measure(text, font_px, bold, italic, mono, families);
        }
        (w, h)
    }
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

type RasterKey = (u64, u32, u32);

trait RasterBytes {
    fn raster_bytes(&self) -> usize;
}

impl RasterBytes for Vec<u32> {
    fn raster_bytes(&self) -> usize {
        self.len().saturating_mul(std::mem::size_of::<u32>())
    }
}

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

struct BoundedRasterCache<V> {
    map: HashMap<RasterKey, (V, usize)>,
    order: VecDeque<RasterKey>,
    cap: usize,
    max_bytes: usize,
    total_bytes: usize,
}

impl<V> BoundedRasterCache<V> {
    fn new(cap: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
            max_bytes,
            total_bytes: 0,
        }
    }

    fn contains_key(&self, key: &RasterKey) -> bool {
        self.map.contains_key(key)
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

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

pub struct FontCache {
    pub webfonts: WebFontRegistry,
    fonts: HashMap<(String, u16, u16, bool, bool, bool), HFONT>,
    measure_fonts: RefCell<HashMap<(String, u16, u16, bool), HFONT>>,
    scratch_dc: HDC,
    dw: Option<DWriteTextMeasurer>,
    svg_cache: BoundedRasterCache<(u32, u32, Vec<u32>)>,
    grad_cache: BoundedRasterCache<Vec<u32>>,
    shadow_cache: BoundedRasterCache<(u32, u32, Vec<u32>)>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self {
            webfonts: WebFontRegistry::default(),
            fonts: HashMap::new(),
            measure_fonts: RefCell::new(HashMap::new()),
            scratch_dc: unsafe { CreateCompatibleDC(None) },
            dw: DWriteTextMeasurer::new(),
            svg_cache: BoundedRasterCache::new(MAX_RASTER_CACHE, MAX_RASTER_CACHE_BYTES),
            grad_cache: BoundedRasterCache::new(MAX_RASTER_CACHE, MAX_RASTER_CACHE_BYTES),
            shadow_cache: BoundedRasterCache::new(MAX_RASTER_CACHE, MAX_RASTER_CACHE_BYTES),
        }
    }
}

impl FontCache {
    pub fn metrics(&self) -> SmartMetrics<'_> {
        SmartMetrics::with_font_cache(self)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get(
        &mut self,
        families: &[String],
        px: f32,
        weight: u16,
        italic: bool,
        mono: bool,
        underline: bool,
        strike: bool,
    ) -> HFONT {
        self.get_for_text(families, px, weight, italic, mono, underline, strike, "")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_for_text(
        &mut self,
        families: &[String],
        px: f32,
        weight: u16,
        italic: bool,
        mono: bool,
        underline: bool,
        strike: bool,
        sample_text: &str,
    ) -> HFONT {
        let w = weight.clamp(100, 900);
        let face = resolve_face(&self.webfonts, families, mono, w, italic, sample_text);
        let key = (face, px.round().clamp(8.0, MAX_FONT_PX) as u16, w, italic, underline, strike);
        *self.fonts.entry(key.clone()).or_insert_with(|| unsafe {
            make_font(&key.0, key.1 as f32, key.2, key.3, key.4, key.5)
        })
    }

    pub fn hfont_count(&self) -> usize {
        self.fonts.len()
    }

    pub fn clear_hfonts(&mut self) {
        unsafe {
            for (_, f) in self.fonts.drain() {
                let _ = DeleteObject(f.into());
            }
            for (_, f) in self.measure_fonts.get_mut().drain() {
                let _ = DeleteObject(f.into());
            }
        }
    }

    pub fn clear_all(&mut self) {
        self.clear_hfonts();
        if let Some(ref mut dw) = self.dw {
            dw.clear_cache();
        }
        self.svg_cache.clear();
        self.grad_cache.clear();
        self.shadow_cache.clear();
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
    pub iframes: &'a HashMap<NodeId, (&'a Surface, i32, i32)>,
}

struct PaintEnv<'a> {
    images: &'a HashMap<String, Rc<Image>>,
    vw: f32,
    vh: f32,
    scroll_x: f32,
    scroll_y: f32,
    canvases: Option<&'a HashMap<NodeId, CanvasBuffer>>,
    media_states: Option<&'a HashMap<NodeId, (bool, f64, f64, bool)>>,
    caret: Option<&'a InputCaret>,
    selection_2d: Option<TextSel>,
    ime_preedit: Option<&'a str>,
    iframes: Option<&'a HashMap<NodeId, (&'a Surface, i32, i32)>>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_page_v2(
    c: &Canvas,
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
) {
    let bg = if root.style.background.is_visible() {
        root.style.background.rgb()
    } else {
        paper_rgb
    };
    let full = RECT { left: 0, top: 0, right: vw, bottom: vh };
    c.fill(&full, bg);

    let env = PaintEnv {
        images,
        vw: vw as f32,
        vh: vh as f32,
        scroll_x,
        scroll_y,
        canvases,
        media_states,
        caret: overlay.caret.as_ref(),
        selection_2d: overlay.selection_2d,
        ime_preedit: overlay.ime_preedit,
        iframes: Some(overlay.iframes),
    };
    paint_box(c, &env, root, scroll_x, scroll_y, 0.0, scroll_y, true, false, None, fonts, 0);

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
        let mr = RECT {
            left: x0.round() as i32,
            top: y0.round() as i32,
            right: x1.round() as i32,
            bottom: y1.round() as i32,
        };
        if mr.right > 0 && mr.left < vw && mr.bottom > 0 && mr.top < vh && mr.right > mr.left && mr.bottom > mr.top {
            c.round(&mr, 2, if active { 0xccff_9800 } else { 0x88ff_e066 });
        }
    }

    let find_ime = if overlay.caret.is_none() { overlay.ime_preedit } else { None };
    paint_chrome_overlays(c, vw, vh, scroll_x, scroll_y, total_w, total_h, find_bar, find_ime, quick_tip, fonts);
}

#[allow(clippy::too_many_arguments)]
fn paint_chrome_overlays(
    c: &Canvas,
    vw: i32,
    vh: i32,
    scroll_x: f32,
    scroll_y: f32,
    total_w: f32,
    total_h: f32,
    find_bar: Option<&FindOverlay<'_>>,
    find_ime: Option<&str>,
    quick_tip: Option<&QuickTip<'_>>,
    fonts: &mut FontCache,
) {
    let has_v = total_h > vh as f32;
    let has_h = total_w > vw as f32 + 1.0;
    if has_v {
        let track_h = if has_h { (vh - 8).max(16) } else { vh };
        let ratio = (vh as f32 / total_h).clamp(0.06, 1.0);
        let thumb_h = (track_h as f32 * ratio) as i32;
        let max_scroll = (total_h - vh as f32).max(1.0);
        let thumb_y = ((scroll_y / max_scroll) * (track_h - thumb_h) as f32) as i32;
        let sb = RECT {
            left: vw - 8,
            top: thumb_y + 2,
            right: vw - 2,
            bottom: (thumb_y + thumb_h - 2).min(track_h),
        };
        c.round(&sb, 3, 0x5588_8888);
    }
    if has_h {
        let track_w = if has_v { (vw - 8).max(16) } else { vw };
        let ratio = (vw as f32 / total_w).clamp(0.06, 1.0);
        let thumb_w = (track_w as f32 * ratio) as i32;
        let max_scroll = (total_w - vw as f32).max(1.0);
        let thumb_x = ((scroll_x / max_scroll) * (track_w - thumb_w) as f32) as i32;
        let sb = RECT {
            left: thumb_x + 2,
            top: vh - 8,
            right: (thumb_x + thumb_w - 2).min(track_w),
            bottom: vh - 2,
        };
        c.round(&sb, 3, 0x5588_8888);
    }

    if let Some(fb) = find_bar {
        draw_find_bar(c, fb, find_ime, vw, vh, has_v, fonts);
    }
    if let Some(tip) = quick_tip {
        draw_quick_tip(c, tip, vw, vh, fonts);
    }
}

#[inline]
fn effective_border_radius(st: &ComputedStyle, w: f32, h: f32) -> f32 {
    if let Some(pct) = st.border_radius_pct {
        (w.min(h) * pct / 100.0).max(0.0)
    } else {
        st.border_radius.max(0.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_box(
    c: &Canvas,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    scroll_x: f32,
    scroll_y: f32,
    sticky_off: f32,
    scrollport_top: f32,
    as_sc: bool,
    has_transform_cb: bool,
    ellipsis_right: Option<i32>,
    fonts: &mut FontCache,
    depth: usize,
) {
    if depth > MAX_PAINT_DEPTH || b.style.opacity <= 0.001 {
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
        && b.style.transform.is_empty()
        && b.style.box_shadows.is_empty()
        && !is_fixed
        && b.style.position == Position::Static;
    let can_cull_x = can_cull && (b.children.is_empty() || b.style.clips_overflow());
    if can_cull && (screen_rect.y + screen_rect.h < -40.0 || screen_rect.y > env.vh + 40.0) {
        return;
    }
    if can_cull_x && (screen_rect.x + screen_rect.w < -40.0 || screen_rect.x > env.vw + 40.0) {
        return;
    }

    let next_tf_cb = has_transform_cb || !b.style.transform.is_empty();
    let mat = (!b.style.transform.is_empty()).then(|| Mat2D::for_box(screen_rect, &b.style));
    if b.style.opacity < 0.999 {
        let bounds = if let Some(m) = mat {
            let corners = [
                m.apply(screen_rect.x, screen_rect.y),
                m.apply(screen_rect.x + screen_rect.w, screen_rect.y),
                m.apply(screen_rect.x + screen_rect.w, screen_rect.y + screen_rect.h),
                m.apply(screen_rect.x, screen_rect.y + screen_rect.h),
            ];
            let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
            let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for (px, py) in corners {
                min_x = min_x.min(px);
                min_y = min_y.min(py);
                max_x = max_x.max(px);
                max_y = max_y.max(py);
            }
            RectF {
                x: min_x,
                y: min_y,
                w: (max_x - min_x).max(0.0),
                h: (max_y - min_y).max(0.0),
            }
        } else {
            screen_rect
        };
        let bx = (bounds.x.floor() as i32).max(0);
        let by = (bounds.y.floor() as i32).max(0);
        let br = ((bounds.x + bounds.w).ceil() as i32).min(env.vw.ceil() as i32);
        let bb = ((bounds.y + bounds.h).ceil() as i32).min(env.vh.ceil() as i32);
        let tw = br - bx;
        let th = bb - by;
        if tw > 0 && th > 0 {
            let tmp = Surface::new(c.dc, tw, th);
            c.copy_backdrop_to(&tmp, bx, by, tw, th);
            {
                let tc = Canvas::new(tmp.dc);
                tc.concat_transform(&Mat2D::translate(-bx as f32, -by as f32).0);
                if let Some(m) = mat {
                    tc.concat_transform(&m.0);
                }
                paint_box_contents(&tc, env, b, screen_rect, eff_sx, eff_sy, next_sticky, cur_sp_top, as_sc, next_tf_cb, ellipsis_right, fonts, depth);
            }
            let alpha = (b.style.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
            c.alpha_blend_surface(&tmp, bx, by, tw, th, alpha);
        }
        return;
    }

    let tf_state = mat.map(|m| {
        let st = c.save_state();
        c.concat_transform(&m.0);
        st
    });

    paint_box_contents(c, env, b, screen_rect, eff_sx, eff_sy, next_sticky, cur_sp_top, as_sc, next_tf_cb, ellipsis_right, fonts, depth);

    if let Some(st) = tf_state {
        c.restore_state(st);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_stacking_path(
    c: &Canvas,
    env: &PaintEnv<'_>,
    sc: &LayoutBox,
    path: &[usize],
    child_sx: f32,
    child_sy: f32,
    sticky_off: f32,
    scrollport_top: f32,
    has_transform_cb: bool,
    ellipsis_right: Option<i32>,
    fonts: &mut FontCache,
    depth: usize,
) {
    let mut cur = sc;
    let mut sx = child_sx;
    let mut sy = child_sy;
    let mut st = sticky_off;
    let mut sp_top = scrollport_top;
    let mut tf_cb = has_transform_cb;
    let mut ell_r = ellipsis_right;
    let mut saved: Vec<(i32, u32)> = Vec::new();
    for &idx in &path[..path.len().saturating_sub(1)] {
        let Some(anc) = cur.children.get(idx) else {
            for s in saved.into_iter().rev() {
                c.restore_state(s);
            }
            return;
        };
        let (eff_sx, eff_sy, next_st, cur_sp_top) = if anc.style.position == Position::Fixed && !tf_cb {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (sx, sy, st + sticky_delta_in_port(anc, sp_top), sp_top)
        };
        if anc.style.clips_overflow() {
            let sr = RectF {
                x: anc.rect.x - eff_sx,
                y: anc.rect.y - eff_sy + next_st,
                w: anc.rect.w,
                h: anc.rect.h,
            };
            let r = RECT {
                left: sr.x.round() as i32,
                top: sr.y.round() as i32,
                right: (sr.x + sr.w).round() as i32,
                bottom: (sr.y + sr.h).round() as i32,
            };
            let rad = effective_border_radius(&anc.style, sr.w, sr.h).round() as i32;
            let state = c.save_state();
            if rad > 0 {
                c.clip_round(&r, rad);
            } else {
                c.clip_rect(r.left, r.top, r.right - r.left, r.bottom - r.top);
            }
            saved.push(state);
            if anc.style.text_overflow_ellipsis {
                ell_r = Some(ell_r.map_or(r.right, |prev| prev.min(r.right)));
            }
        }
        tf_cb = tf_cb || !anc.style.transform.is_empty();
        sx = eff_sx + anc.scroll_x;
        sy = eff_sy + anc.scroll_y;
        st = next_st;
        sp_top = if is_scrollable_style(&anc.style) { anc.rect.y + anc.scroll_y } else { cur_sp_top };
        cur = anc;
    }
    if let Some(&last) = path.last() {
        if let Some(target) = cur.children.get(last) {
            paint_box(c, env, target, sx, sy, st, sp_top, target.style.is_stacking_context(), tf_cb, ell_r, fonts, depth);
        }
    }
    for s in saved.into_iter().rev() {
        c.restore_state(s);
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

fn hash_bytes<T: Hash>(val: T) -> u64 {
    let mut h = DefaultHasher::new();
    val.hash(&mut h);
    h.finish()
}

fn paint_box_shadows(
    c: &Canvas,
    b: &LayoutBox,
    r: &RECT,
    inset: bool,
    fonts: &mut FontCache,
) {
    let bw = r.right - r.left;
    let bh = r.bottom - r.top;
    if bw <= 0 || bh <= 0 || b.style.box_shadows.is_empty() {
        return;
    }
    let rad = effective_border_radius(&b.style, bw as f32, bh as f32);
    let rad_i = rad.round() as i32;
    for sh in b.style.box_shadows.iter().rev() {
        if sh.inset != inset || sh.color.a == 0 {
            continue;
        }
        let blur = sh.blur.max(0.0);
        let key = (
            hash_bytes((
                rad.to_bits(),
                blur.to_bits(),
                sh.spread.to_bits(),
                sh.color.argb(),
                inset,
            )),
            bw as u32,
            bh as u32,
        );
        if !fonts.shadow_cache.contains_key(&key) {
            if let Some(entry) = draw_rounded_shadow_bgra(
                bw as u32,
                bh as u32,
                rad,
                blur,
                sh.spread,
                sh.color.rgb(),
                sh.color.a,
                inset,
            ) {
                fonts.shadow_cache.insert(key, entry);
            }
        }
        if let Some((sw, sh_h, ref pixels)) = fonts.shadow_cache.get(&key) {
            let ox = sh.offset_x.round() as i32;
            let oy = sh.offset_y.round() as i32;
            let (dx, dy) = if inset {
                (r.left + ox, r.top + oy)
            } else {
                let pad_x = (((*sw as f32 - bw as f32) * 0.5).round() as i32).max(0);
                let pad_y = (((*sh_h as f32 - bh as f32) * 0.5).round() as i32).max(0);
                (r.left + ox - pad_x, r.top + oy - pad_y)
            };
            c.blit_bgra(dx, dy, *sw as i32, *sh_h as i32, *sw, *sh_h, pixels);
        } else if !inset {
            let ox = sh.offset_x.round() as i32;
            let oy = sh.offset_y.round() as i32;
            let sp = sh.spread.round() as i32;
            let fb = RECT {
                left: r.left + ox - sp,
                top: r.top + oy - sp,
                right: r.right + ox + sp,
                bottom: r.bottom + oy + sp,
            };
            c.round(&fb, (rad_i + sp).max(0), sh.color.argb());
        }
    }
}

fn draw_image_fitted(c: &Canvas, img: &Image, r: &RECT, rad: i32, fit: ObjectFit) {
    let bw = r.right - r.left;
    let bh = r.bottom - r.top;
    if bw <= 0 || bh <= 0 {
        return;
    }
    let (iw, ih) = img.size();
    if iw <= 0 || ih <= 0 || fit == ObjectFit::Fill {
        if rad > 0 {
            c.image_round(img, r, rad);
        } else {
            c.image(img, r);
        }
        return;
    }
    let (dw, dh) = match fit {
        ObjectFit::Contain => {
            let s = (bw as f32 / iw as f32).min(bh as f32 / ih as f32);
            ((iw as f32 * s).round() as i32, (ih as f32 * s).round() as i32)
        }
        ObjectFit::Cover => {
            let s = (bw as f32 / iw as f32).max(bh as f32 / ih as f32);
            ((iw as f32 * s).round() as i32, (ih as f32 * s).round() as i32)
        }
        ObjectFit::None => (iw, ih),
        ObjectFit::ScaleDown => {
            if iw > bw || ih > bh {
                let s = (bw as f32 / iw as f32).min(bh as f32 / ih as f32);
                ((iw as f32 * s).round() as i32, (ih as f32 * s).round() as i32)
            } else {
                (iw, ih)
            }
        }
        ObjectFit::Fill => (bw, bh),
    };
    let dx = r.left + (bw - dw) / 2;
    let dy = r.top + (bh - dh) / 2;
    let dst = RECT {
        left: dx,
        top: dy,
        right: dx + dw.max(1),
        bottom: dy + dh.max(1),
    };
    let st = c.save_state();
    if rad > 0 {
        c.clip_round(r, rad);
    } else {
        c.clip_rect(r.left, r.top, bw, bh);
    }
    c.image(img, &dst);
    c.restore_state(st);
}

#[allow(clippy::too_many_arguments)]
fn paint_bg_url(
    c: &Canvas,
    img: &Image,
    r: &RECT,
    rad: i32,
    size: BgSize,
    repeat: BgRepeat,
    pos_x: BgPos,
    pos_y: BgPos,
) {
    let bw = r.right - r.left;
    let bh = r.bottom - r.top;
    if bw <= 0 || bh <= 0 {
        return;
    }
    let (iw, ih) = img.size();
    if iw <= 0 || ih <= 0 {
        return;
    }
    let (tw, th) = match size {
        BgSize::Cover => {
            let s = (bw as f32 / iw as f32).max(bh as f32 / ih as f32);
            (((iw as f32 * s).round() as i32).max(1), ((ih as f32 * s).round() as i32).max(1))
        }
        BgSize::Contain => {
            let s = (bw as f32 / iw as f32).min(bh as f32 / ih as f32);
            (((iw as f32 * s).round() as i32).max(1), ((ih as f32 * s).round() as i32).max(1))
        }
        BgSize::Auto => (iw.max(1), ih.max(1)),
        BgSize::Dims(sw, sh) => {
            let rw = match sw {
                SizeVal::Px(px) => Some(px),
                SizeVal::Pct(p) => Some(bw as f32 * p / 100.0),
                SizeVal::Auto => None,
            };
            let rh = match sh {
                SizeVal::Px(px) => Some(px),
                SizeVal::Pct(p) => Some(bh as f32 * p / 100.0),
                SizeVal::Auto => None,
            };
            let (fw, fh) = match (rw, rh) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, w * ih as f32 / iw as f32),
                (None, Some(h)) => (h * iw as f32 / ih as f32, h),
                (None, None) => (iw as f32, ih as f32),
            };
            ((fw.round() as i32).max(1), (fh.round() as i32).max(1))
        }
    };
    let ox = r.left
        + match pos_x {
            BgPos::Pct(p) => ((bw - tw) as f32 * p / 100.0).round() as i32,
            BgPos::Px(px) => px.round() as i32,
        };
    let oy = r.top
        + match pos_y {
            BgPos::Pct(p) => ((bh - th) as f32 * p / 100.0).round() as i32,
            BgPos::Px(py) => py.round() as i32,
        };
    let st = c.save_state();
    if rad > 0 {
        c.clip_round(r, rad);
    } else {
        c.clip_rect(r.left, r.top, bw, bh);
    }
    match repeat {
        BgRepeat::NoRepeat => {
            c.image(img, &RECT { left: ox, top: oy, right: ox + tw, bottom: oy + th });
        }
        BgRepeat::RepeatX => {
            let mut x = ox;
            if x > r.left {
                x -= ((x - r.left + tw - 1) / tw) * tw;
            }
            let mut n = 0;
            while x < r.right && n < 256 {
                c.image(img, &RECT { left: x, top: oy, right: x + tw, bottom: oy + th });
                x += tw;
                n += 1;
            }
        }
        BgRepeat::RepeatY => {
            let mut y = oy;
            if y > r.top {
                y -= ((y - r.top + th - 1) / th) * th;
            }
            let mut n = 0;
            while y < r.bottom && n < 256 {
                c.image(img, &RECT { left: ox, top: y, right: ox + tw, bottom: y + th });
                y += th;
                n += 1;
            }
        }
        BgRepeat::Repeat => {
            let mut start_x = ox;
            if start_x > r.left {
                start_x -= ((start_x - r.left + tw - 1) / tw) * tw;
            }
            let mut y = oy;
            if y > r.top {
                y -= ((y - r.top + th - 1) / th) * th;
            }
            let mut ny = 0;
            while y < r.bottom && ny < 256 {
                let mut x = start_x;
                let mut nx = 0;
                while x < r.right && nx < 256 {
                    c.image(img, &RECT { left: x, top: y, right: x + tw, bottom: y + th });
                    x += tw;
                    nx += 1;
                }
                y += th;
                ny += 1;
            }
        }
    }
    c.restore_state(st);
}

fn paint_background_image(
    c: &Canvas,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    r: &RECT,
    rad: i32,
    fonts: &mut FontCache,
) {
    let bw = r.right - r.left;
    let bh = r.bottom - r.top;
    if bw <= 0 || bh <= 0 {
        return;
    }
    match &b.style.background_image {
        BackgroundImage::None => {}
        BackgroundImage::Url(url) => {
            if let Some(img) = env.images.get(url) {
                paint_bg_url(
                    c,
                    img,
                    r,
                    rad,
                    b.style.background_size,
                    b.style.background_repeat,
                    b.style.bg_pos_x,
                    b.style.bg_pos_y,
                );
            }
        }
        BackgroundImage::LinearGradient { angle_deg, stops } => {
            let norm = normalize_gradient_stops(stops);
            if norm.is_empty() {
                return;
            }
            let rw = (bw as u32).clamp(1, MAX_D2D_DIM);
            let rh = (bh as u32).clamp(1, MAX_D2D_DIM);
            let radius = effective_border_radius(&b.style, bw as f32, bh as f32);
            let mut h = DefaultHasher::new();
            0u8.hash(&mut h);
            angle_deg.to_bits().hash(&mut h);
            radius.to_bits().hash(&mut h);
            for &(p, rgb, a) in &norm {
                p.to_bits().hash(&mut h);
                rgb.hash(&mut h);
                a.hash(&mut h);
            }
            let key = (h.finish(), rw, rh);
            if !fonts.grad_cache.contains_key(&key) {
                if let Some(pixels) = draw_linear_gradient_bgra(rw, rh, *angle_deg, radius, &norm) {
                    fonts.grad_cache.insert(key, pixels);
                }
            }
            if let Some(pixels) = fonts.grad_cache.get(&key) {
                c.blit_bgra(r.left, r.top, bw, bh, rw, rh, pixels);
            }
        }
        BackgroundImage::RadialGradient { stops } => {
            let norm = normalize_gradient_stops(stops);
            if norm.is_empty() {
                return;
            }
            let rw = (bw as u32).clamp(1, MAX_D2D_DIM);
            let rh = (bh as u32).clamp(1, MAX_D2D_DIM);
            let radius = effective_border_radius(&b.style, bw as f32, bh as f32);
            let mut h = DefaultHasher::new();
            1u8.hash(&mut h);
            radius.to_bits().hash(&mut h);
            for &(p, rgb, a) in &norm {
                p.to_bits().hash(&mut h);
                rgb.hash(&mut h);
                a.hash(&mut h);
            }
            let key = (h.finish(), rw, rh);
            if !fonts.grad_cache.contains_key(&key) {
                if let Some(pixels) = draw_radial_gradient_bgra(rw, rh, radius, &norm) {
                    fonts.grad_cache.insert(key, pixels);
                }
            }
            if let Some(pixels) = fonts.grad_cache.get(&key) {
                c.blit_bgra(r.left, r.top, bw, bh, rw, rh, pixels);
            }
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

fn draw_play_pause_icon(c: &Canvas, cx: i32, cy: i32, playing: bool, color: u32) {
    if playing {
        c.shade(&RECT { left: cx - 5, top: cy - 5, right: cx - 2, bottom: cy + 5 }, color);
        c.shade(&RECT { left: cx + 2, top: cy - 5, right: cx + 5, bottom: cy + 5 }, color);
    } else {
        for col in 0..9 {
            let half = (8 - col) / 2;
            c.shade(
                &RECT {
                    left: cx - 4 + col,
                    top: cy - half,
                    right: cx - 3 + col,
                    bottom: cy + half + 1,
                },
                color,
            );
        }
    }
}

fn draw_mute_icon(c: &Canvas, cx: i32, cy: i32, muted: bool, color: u32) {
    c.shade(&RECT { left: cx - 6, top: cy - 3, right: cx - 2, bottom: cy + 3 }, color);
    c.shade(&RECT { left: cx - 2, top: cy - 5, right: cx, bottom: cy + 5 }, color);
    if muted {
        let mut i = -4;
        while i <= 4 {
            c.shade(&RECT { left: cx + 3 + i / 2, top: cy + i / 2, right: cx + 5 + i / 2, bottom: cy + i / 2 + 2 }, 0xffff_6b6b);
            i += 2;
        }
        c.shade(&RECT { left: cx + 2, top: cy - 3, right: cx + 4, bottom: cy + 3 }, 0xffff_6b6b);
    } else {
        c.shade(&RECT { left: cx + 2, top: cy - 3, right: cx + 3, bottom: cy + 3 }, color);
        c.shade(&RECT { left: cx + 4, top: cy - 5, right: cx + 5, bottom: cy + 5 }, color);
    }
}

fn draw_video_box(
    c: &Canvas,
    env: &PaintEnv<'_>,
    node: NodeId,
    poster: Option<&str>,
    controls: bool,
    fit: ObjectFit,
    r: &RECT,
    rad: i32,
    fonts: &mut FontCache,
) {
    let bw = r.right - r.left;
    let bh = r.bottom - r.top;
    if bw <= 0 || bh <= 0 {
        return;
    }
    if rad > 0 {
        c.round(r, rad, 0xff10_1014);
    } else {
        c.shade(r, 0xff10_1014);
    }
    if let Some(poster_url) = poster {
        if let Some(img) = env.images.get(poster_url) {
            draw_image_fitted(c, img, r, rad, fit);
        }
    }
    if !controls {
        return;
    }
    let (playing, pos, dur, muted) = env
        .media_states
        .and_then(|m| m.get(&node).copied())
        .unwrap_or((false, 0.0, 0.0, false));
    if bh < 36 || bw < 80 {
        return;
    }
    let bar_h = 34.min(bh / 2).max(24);
    let bar = RECT {
        left: r.left,
        top: r.bottom - bar_h,
        right: r.right,
        bottom: r.bottom,
    };
    c.shade(&bar, 0xcc14_141a);
    let cy = (bar.top + bar.bottom) / 2;
    draw_play_pause_icon(c, bar.left + 18, cy, playing, 0xffff_ffff);

    let right_icons_w = if bw >= 180 { 52 } else { 28 };
    let time_w = if bw >= 260 { 84 } else { 0 };
    let track_l = bar.left + 36;
    let track_r = (bar.right - right_icons_w - time_w - 8).max(track_l + 16);
    let track = RECT { left: track_l, top: cy - 2, right: track_r, bottom: cy + 2 };
    c.round(&track, 2, 0x66ff_ffff);
    let frac = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
    let fill_w = ((track.right - track.left) as f64 * frac).round() as i32;
    if fill_w > 0 {
        c.round(&RECT { right: (track.left + fill_w).min(track.right), ..track }, 2, 0xff4f_8cff);
    }

    if time_w > 0 {
        let label = format!("{} / {}", format_media_time(pos), format_media_time(dur));
        let font = fonts.get(&[], 11.0, 400, false, false, false, false);
        let trc = RECT {
            left: track_r + 6,
            top: bar.top,
            right: bar.right - right_icons_w - 2,
            bottom: bar.bottom,
        };
        draw_text_flags(
            c,
            &label,
            &trc,
            font,
            Color { r: 220, g: 220, b: 230, a: 255 },
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }

    draw_mute_icon(c, bar.right - if bw >= 180 { 40 } else { 16 }, cy, muted, 0xffe8_e8f0);
    if bw >= 180 {
        let fx = bar.right - 16;
        c.ring(
            &RECT { left: fx - 5, top: cy - 4, right: fx + 5, bottom: cy + 4 },
            1,
            1,
            0xffe8_e8f0,
            0xffe8_e8f0,
        );
    }
}

fn draw_audio_box(
    c: &Canvas,
    env: &PaintEnv<'_>,
    node: NodeId,
    r: &RECT,
    fonts: &mut FontCache,
) {
    let bw = r.right - r.left;
    let bh = r.bottom - r.top;
    if bw <= 0 || bh <= 0 {
        return;
    }
    let pill_rad = (bh / 2).min(20);
    c.round(r, pill_rad, 0xff1e_1e26);
    c.ring(r, pill_rad, 1, 0xff3a_3a46, 0xff3a_3a46);
    let (playing, pos, dur, muted) = env
        .media_states
        .and_then(|m| m.get(&node).copied())
        .unwrap_or((false, 0.0, 0.0, false));
    let cy = (r.top + r.bottom) / 2;
    draw_play_pause_icon(c, r.left + 20, cy, playing, 0xffff_ffff);

    let time_w = if bw >= 200 { 80 } else { 0 };
    let track_l = r.left + 38;
    let track_r = (r.right - 34 - time_w).max(track_l + 12);
    if bw >= 80 {
        let track = RECT { left: track_l, top: cy - 2, right: track_r, bottom: cy + 2 };
        c.round(&track, 2, 0x55ff_ffff);
        let frac = if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
        let fill_w = ((track.right - track.left) as f64 * frac).round() as i32;
        if fill_w > 0 {
            c.round(&RECT { right: (track.left + fill_w).min(track.right), ..track }, 2, 0xff4f_8cff);
        }
    }
    if time_w > 0 {
        let label = format!("{} / {}", format_media_time(pos), format_media_time(dur));
        let font = fonts.get(&[], 11.0, 400, false, false, false, false);
        let trc = RECT {
            left: track_r + 6,
            top: r.top,
            right: r.right - 30,
            bottom: r.bottom,
        };
        draw_text_flags(
            c,
            &label,
            &trc,
            font,
            Color { r: 220, g: 220, b: 230, a: 255 },
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
    draw_mute_icon(c, r.right - 18, cy, muted, 0xffe8_e8f0);
}

#[allow(clippy::too_many_arguments)]
fn paint_box_contents(
    c: &Canvas,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    sr: RectF,
    eff_sx: f32,
    eff_sy: f32,
    next_sticky: f32,
    cur_sp_top: f32,
    as_sc: bool,
    has_transform_cb: bool,
    ellipsis_right: Option<i32>,
    fonts: &mut FontCache,
    depth: usize,
) {
    if depth > MAX_PAINT_DEPTH {
        return;
    }
    let r = RECT {
        left: sr.x.round() as i32,
        top: sr.y.round() as i32,
        right: (sr.x + sr.w).round() as i32,
        bottom: (sr.y + sr.h).round() as i32,
    };
    let rad = effective_border_radius(&b.style, sr.w, sr.h).round() as i32;
    let self_visible = b.style.visibility == Visibility::Visible;
    let is_bg_box = !matches!(
        b.kind,
        BoxKind::TextRun { .. } | BoxKind::Hr | BoxKind::Input { input_kind: 1, .. }
    );

    if self_visible {
        if is_bg_box {
            paint_box_shadows(c, b, &r, false, fonts);
            if b.style.background.is_visible() {
                let argb = b.style.background.argb();
                if rad > 0 {
                    c.round(&r, rad, argb);
                } else {
                    c.shade(&r, argb);
                }
            }
            paint_background_image(c, env, b, &r, rad, fonts);
            if b.style.box_shadows.iter().any(|sh| sh.inset && sh.color.a > 0) {
                let st = c.save_state();
                if rad > 0 {
                    c.clip_round(&r, rad);
                } else {
                    c.clip_rect(r.left, r.top, r.right - r.left, r.bottom - r.top);
                }
                paint_box_shadows(c, b, &r, true, fonts);
                c.restore_state(st);
            }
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
                let t = bw.top.round().max(1.0) as i32;
                c.ring(&r, rad, t, ct, ct);
            } else {
                if bw.top > 0.0 && (ct >> 24) > 0 {
                    c.shade(&RECT { bottom: r.top + bw.top.round().max(1.0) as i32, ..r }, ct);
                }
                if bw.bottom > 0.0 && (cb_col >> 24) > 0 {
                    c.shade(&RECT { top: r.bottom - bw.bottom.round().max(1.0) as i32, ..r }, cb_col);
                }
                if bw.left > 0.0 && (cl >> 24) > 0 {
                    c.shade(&RECT { right: r.left + bw.left.round().max(1.0) as i32, ..r }, cl);
                }
                if bw.right > 0.0 && (cr >> 24) > 0 {
                    c.shade(&RECT { left: r.right - bw.right.round().max(1.0) as i32, ..r }, cr);
                }
            }
        }

        match &b.kind {
            BoxKind::Container => {}
            BoxKind::Hr => {
                let col = if b.style.border_color.is_visible() { b.style.border_color.argb() } else { 0xffd0_d0d5 };
                c.shade(&RECT { bottom: r.top + 1, ..r }, col);
            }
            BoxKind::TextRun { text, .. } => {
                if b.style.background.is_visible() {
                    c.shade(&r, b.style.background.argb());
                }
                if let Some(sel_doc) = env.selection_2d {
                    let sel_screen = TextSel {
                        x0: sel_doc.x0 - env.scroll_x,
                        y0: sel_doc.y0 - env.scroll_y,
                        x1: sel_doc.x1 - env.scroll_x,
                        y1: sel_doc.y1 - env.scroll_y,
                    };
                    if let Some((lx, rx)) = text_run_sel_span(sr, sel_screen) {
                        let sl = lx.round() as i32;
                        let sr_x = rx.round() as i32;
                        if sr_x > sl && r.bottom > r.top {
                            c.shade(
                                &RECT { left: sl, top: r.top, right: sr_x, bottom: r.bottom },
                                0x5533_99ff,
                            );
                        }
                    }
                }
                let font = fonts.get_for_text(
                    &b.style.font_family,
                    b.style.font_size,
                    b.style.font_weight,
                    b.style.font_italic,
                    b.style.font_mono,
                    b.style.text_deco == TextDeco::Underline,
                    b.style.text_deco == TextDeco::LineThrough,
                    text,
                );
                let own_ell = (b.style.clips_overflow() && b.style.text_overflow_ellipsis).then_some(r.right);
                if let Some(ell_r) = ellipsis_right.or(own_ell).filter(|&er| r.right > er) {
                    let clip_rc = RECT { right: ell_r.max(r.left), ..r };
                    draw_text_flags(
                        c,
                        text,
                        &clip_rc,
                        font,
                        b.style.color,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                } else {
                    draw_text_raw(c, text, &r, font, b.style.color);
                }
            }
            BoxKind::Image { src, alt, .. } => {
                if let Some(img) = env.images.get(src) {
                    draw_image_fitted(c, img, &r, rad, b.style.object_fit);
                } else if !alt.trim().is_empty() {
                    c.ring(&r, 3, 1, 0xffcc_ccd2, 0xffcc_ccd2);
                    let font = fonts.get(&[], 12.0, 400, false, false, false, false);
                    draw_text_raw(c, alt, &RECT { left: r.left + 4, right: r.right - 4, ..r }, font, Color { r: 100, g: 100, b: 110, a: 255 });
                }
            }
            BoxKind::Svg { xml, .. } => {
                let tw = r.right - r.left;
                let th = r.bottom - r.top;
                if tw > 0 && th > 0 && !xml.is_empty() {
                    let rw = (tw as u32).clamp(1, MAX_D2D_DIM);
                    let rh = (th as u32).clamp(1, MAX_D2D_DIM);
                    let key = (hash_bytes(xml), rw, rh);
                    if !fonts.svg_cache.contains_key(&key) {
                        if let Some(entry) = rasterize_svg(xml, rw, rh) {
                            fonts.svg_cache.insert(key, entry);
                        }
                    }
                    if let Some((sw, sh, ref pixels)) = fonts.svg_cache.get(&key) {
                        c.blit_bgra(r.left, r.top, tw, th, *sw, *sh, pixels);
                    }
                }
            }
            BoxKind::Canvas { node } => {
                if let Some(cb) = env.canvases.and_then(|m| m.get(node)) {
                    c.blit_bgra(
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        cb.width,
                        cb.height,
                        &cb.pixels,
                    );
                }
            }
            BoxKind::Iframe { node } => {
                let bw = &b.style.border_width;
                let pad = &b.style.padding;
                let cr = RECT {
                    left: r.left + (bw.left + pad.left).round() as i32,
                    top: r.top + (bw.top + pad.top).round() as i32,
                    right: r.right - (bw.right + pad.right).round() as i32,
                    bottom: r.bottom - (bw.bottom + pad.bottom).round() as i32,
                };
                let cw = cr.right - cr.left;
                let ch = cr.bottom - cr.top;
                let has_border = bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0;
                if let Some(&(surf, sw, sh)) = env.iframes.and_then(|m| m.get(node)) {
                    if cw > 0 && ch > 0 {
                        let eff_sw = if sw > 0 { sw.min(surf.w) } else { surf.w };
                        let eff_sh = if sh > 0 { sh.min(surf.h) } else { surf.h };
                        if eff_sw > 0 && eff_sh > 0 {
                            let st = c.save_state();
                            if rad > 0 {
                                c.clip_round(&cr, rad);
                            } else {
                                c.clip_rect(cr.left, cr.top, cw, ch);
                            }
                            unsafe {
                                if eff_sw == cw && eff_sh == ch {
                                    let _ = BitBlt(c.dc, cr.left, cr.top, cw, ch, Some(surf.dc), 0, 0, SRCCOPY);
                                } else {
                                    SetStretchBltMode(c.dc, HALFTONE);
                                    let _ = StretchBlt(
                                        c.dc,
                                        cr.left,
                                        cr.top,
                                        cw,
                                        ch,
                                        Some(surf.dc),
                                        0,
                                        0,
                                        eff_sw,
                                        eff_sh,
                                        SRCCOPY,
                                    );
                                }
                            }
                            c.restore_state(st);
                        }
                    }
                } else {
                    if !b.style.background.is_visible() && cw > 0 && ch > 0 {
                        c.round(&cr, rad.max(2), 0xfff6_f7f9);
                    }
                    if !has_border {
                        c.ring(&r, rad.max(2), 1, 0xffc8_cdd5, 0xffc8_cdd5);
                    }
                }
            }
            BoxKind::Video { node, poster, controls, .. } => {
                draw_video_box(c, env, *node, poster.as_deref(), *controls, b.style.object_fit, &r, rad, fonts);
            }
            BoxKind::Audio { node, .. } => {
                draw_audio_box(c, env, *node, &r, fonts);
            }
            BoxKind::Input { value, placeholder, password, focused, multiline, input_kind } => {
                draw_input_box(c, env, b, value, placeholder, *password, *focused, *multiline, *input_kind, &r, rad, fonts);
            }
            BoxKind::Button { label } => {
                let bg = if b.style.background.is_visible() { b.style.background.argb() } else { 0xffef_eff2 };
                c.round(&r, rad.max(4), bg);
                c.ring(&r, rad.max(4), 1, 0xff9a_9aa4, 0xff9a_9aa4);
                let font = fonts.get_for_text(&b.style.font_family, b.style.font_size, b.style.font_weight, b.style.font_italic, b.style.font_mono, false, false, label);
                draw_text_raw_center(c, label, &r, font, b.style.color);
            }
            BoxKind::Checkbox { checked, radio } => {
                let sq = RECT { left: r.left + 2, top: r.top + 2, right: r.left + 16, bottom: r.top + 16 };
                let edge = if *checked { 0xff0b_57d0 } else { 0xff77_7780 };
                if *radio {
                    c.round(&sq, 7, 0xffff_ffff);
                    c.ring(&sq, 7, 1, edge, edge);
                    if *checked {
                        let dot = RECT { left: sq.left + 3, top: sq.top + 3, right: sq.right - 3, bottom: sq.bottom - 3 };
                        c.round(&dot, 4, 0xff0b_57d0);
                    }
                } else {
                    c.round(&sq, 3, if *checked { 0xff0b_57d0 } else { 0xffff_ffff });
                    c.ring(&sq, 3, 1, edge, edge);
                    if *checked {
                        let font = fonts.get(&[], 11.0, 700, false, false, false, false);
                        draw_text_raw_center(c, "✓", &sq, font, Color::WHITE);
                    }
                }
            }
            BoxKind::Select { selected_label } => {
                c.round(&r, 4, 0xffff_ffff);
                c.ring(&r, 4, 1, 0xff88_8892, 0xff88_8892);
                let font = fonts.get_for_text(&b.style.font_family, b.style.font_size, b.style.font_weight, b.style.font_italic, b.style.font_mono, false, false, selected_label);
                let label_rc = RECT {
                    left: r.left + 8,
                    top: r.top + 2,
                    right: (r.right - 22).max(r.left + 8),
                    bottom: r.bottom - 2,
                };
                draw_text_flags(
                    c,
                    selected_label,
                    &label_rc,
                    font,
                    Color::BLACK,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                let arrow_rc = RECT {
                    left: (r.right - 22).max(r.left),
                    top: r.top + 2,
                    right: r.right - 6,
                    bottom: r.bottom - 2,
                };
                draw_text_flags(
                    c,
                    "▾",
                    &arrow_rc,
                    font,
                    Color { r: 70, g: 70, b: 80, a: 255 },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
    }

    let next_ell_r = if b.style.clips_overflow() && b.style.text_overflow_ellipsis {
        Some(ellipsis_right.map_or(r.right, |prev| prev.min(r.right)))
    } else {
        ellipsis_right
    };
    let clip_state = if b.style.clips_overflow() && !b.children.is_empty() {
        let st = c.save_state();
        if rad > 0 {
            c.clip_round(&r, rad);
        } else {
            c.clip_rect(r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
        Some(st)
    } else {
        None
    };

    let child_sx = eff_sx + b.scroll_x;
    let child_sy = eff_sy + b.scroll_y;
    let child_sp_top = if is_scrollable_style(&b.style) { b.rect.y + b.scroll_y } else { cur_sp_top };
    if as_sc {
        let layers = collect_stacking_layers(b);
        for path in &layers.neg {
            paint_stacking_path(c, env, b, path, child_sx, child_sy, next_sticky, child_sp_top, has_transform_cb, next_ell_r, fonts, depth + 1);
        }
        for ch in &b.children {
            if is_promoted_child(ch) {
                continue;
            }
            paint_box(c, env, ch, child_sx, child_sy, next_sticky, child_sp_top, false, has_transform_cb, next_ell_r, fonts, depth + 1);
        }
        for path in &layers.zero {
            paint_stacking_path(c, env, b, path, child_sx, child_sy, next_sticky, child_sp_top, has_transform_cb, next_ell_r, fonts, depth + 1);
        }
        for path in &layers.pos {
            paint_stacking_path(c, env, b, path, child_sx, child_sy, next_sticky, child_sp_top, has_transform_cb, next_ell_r, fonts, depth + 1);
        }
    } else {
        for ch in &b.children {
            if is_promoted_child(ch) {
                continue;
            }
            paint_box(c, env, ch, child_sx, child_sy, next_sticky, child_sp_top, false, has_transform_cb, next_ell_r, fonts, depth + 1);
        }
    }

    if self_visible {
        let inner_w = r.right - r.left;
        let inner_h = r.bottom - r.top;
        let has_v = matches!(b.style.overflow_y, Overflow::Auto | Overflow::Scroll)
            && b.scroll_content_h > b.rect.h + 1.0
            && inner_h > 12
            && inner_w > 10;
        let has_h = matches!(b.style.overflow_x, Overflow::Auto | Overflow::Scroll)
            && b.scroll_content_w > b.rect.w + 1.0
            && inner_w > 12
            && inner_h > 10;
        if has_v {
            let track_h = if has_h { (inner_h - 8).max(12) } else { inner_h };
            let ratio = (b.rect.h / b.scroll_content_h).clamp(0.08, 1.0);
            let thumb_h = (track_h as f32 * ratio).max(14.0).min(track_h as f32) as i32;
            let max_sy = (b.scroll_content_h - b.rect.h).max(1.0);
            let thumb_y = ((b.scroll_y / max_sy).clamp(0.0, 1.0) * (track_h - thumb_h) as f32) as i32;
            let sb = RECT {
                left: r.right - 7,
                top: r.top + thumb_y + 2,
                right: r.right - 2,
                bottom: (r.top + thumb_y + thumb_h - 2).min(r.top + track_h),
            };
            if sb.bottom > sb.top {
                c.round(&sb, 2, 0x6688_8888);
            }
        }
        if has_h {
            let track_w = if has_v { (inner_w - 8).max(12) } else { inner_w };
            let ratio = (b.rect.w / b.scroll_content_w).clamp(0.08, 1.0);
            let thumb_w = (track_w as f32 * ratio).max(14.0).min(track_w as f32) as i32;
            let max_sx = (b.scroll_content_w - b.rect.w).max(1.0);
            let thumb_x = ((b.scroll_x / max_sx).clamp(0.0, 1.0) * (track_w - thumb_w) as f32) as i32;
            let sb = RECT {
                left: r.left + thumb_x + 2,
                top: r.bottom - 7,
                right: (r.left + thumb_x + thumb_w - 2).min(r.left + track_w),
                bottom: r.bottom - 2,
            };
            if sb.right > sb.left {
                c.round(&sb, 2, 0x6688_8888);
            }
        }
    }

    if let Some(st) = clip_state {
        c.restore_state(st);
    }
}

fn draw_find_bar(
    c: &Canvas,
    fb: &FindOverlay<'_>,
    ime_preedit: Option<&str>,
    vw: i32,
    vh: i32,
    has_v: bool,
    fonts: &mut FontCache,
) {
    if vw < 120 || vh < 48 {
        return;
    }
    let bar_w = 280.min((vw - 24).max(120));
    let bar_h = 32;
    let right_pad = if has_v { 16 } else { 10 };
    let bar = RECT {
        left: vw - right_pad - bar_w,
        top: 10,
        right: vw - right_pad,
        bottom: 10 + bar_h,
    };
    c.round(&bar, 6, 0xf5ff_ffff);
    c.ring(&bar, 6, 1, 0xffd0_d7de, 0xffd0_d7de);
    let pre = ime_preedit.filter(|s| !s.is_empty());
    let sample = if fb.query.is_empty() { pre.unwrap_or("") } else { fb.query };
    let font = fonts.get_for_text(&[], 13.0, 400, false, false, false, false, sample);
    let query_rc = RECT {
        left: bar.left + 10,
        top: bar.top,
        right: (bar.right - 64).max(bar.left + 10),
        bottom: bar.bottom,
    };
    let fg_col = Color { r: 32, g: 33, b: 36, a: 255 };
    if let Some(pre_s) = pre {
        let pre_font = fonts.get_for_text(&[], 13.0, 400, false, false, false, false, pre_s);
        let qw = measure_text_wh(c, fb.query, font).0;
        let (pw, ph) = measure_text_wh(c, pre_s, pre_font);
        let avail = (query_rc.right - query_rc.left).max(0);
        let scroll_off = single_line_scroll_off(qw + pw, avail);
        let st = c.save_state();
        c.clip_rect(query_rc.left, query_rc.top, avail, (query_rc.bottom - query_rc.top).max(0));
        let base_x = query_rc.left - scroll_off;
        if !fb.query.is_empty() {
            draw_text_raw(c, fb.query, &RECT { left: base_x, ..query_rc }, font, fg_col);
        }
        let pre_x = base_x + qw;
        draw_text_raw(c, pre_s, &RECT { left: pre_x, ..query_rc }, pre_font, fg_col);
        if pw > 0 {
            let ul_y = ((query_rc.top + query_rc.bottom + ph) / 2).clamp(query_rc.top, query_rc.bottom - 2);
            c.shade(&RECT { left: pre_x, top: ul_y, right: pre_x + pw, bottom: ul_y + 1 }, 0xff0b_57d0);
        }
        c.restore_state(st);
    } else {
        draw_text_flags(
            c,
            fb.query,
            &query_rc,
            font,
            fg_col,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }
    let count = if fb.total == 0 {
        "0/0".to_string()
    } else {
        format!("{}/{}", fb.active_idx.saturating_add(1).min(fb.total), fb.total)
    };
    let count_rc = RECT {
        left: (bar.right - 62).max(bar.left),
        top: bar.top,
        right: bar.right - 10,
        bottom: bar.bottom,
    };
    draw_text_flags(
        c,
        &count,
        &count_rc,
        font,
        Color { r: 95, g: 99, b: 104, a: 255 },
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
}

fn measure_wrapped_h(c: &Canvas, text: &str, font: HFONT, max_w: i32) -> (i32, i32) {
    if text.is_empty() || max_w <= 0 {
        return (0, 0);
    }
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut mrc = RECT { left: 0, top: 0, right: max_w, bottom: 0 };
    unsafe {
        let old = SelectObject(c.dc, font.into());
        DrawTextW(c.dc, &mut buf, &mut mrc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(c.dc, old);
    }
    (mrc.right.max(0), mrc.bottom.max(12))
}

fn draw_quick_tip(c: &Canvas, tip: &QuickTip<'_>, vw: i32, vh: i32, fonts: &mut FontCache) {
    if tip.text.trim().is_empty() || vw < 80 || vh < 48 {
        return;
    }
    let max_tw = 320.min((vw - 36).max(60));
    let head_font = fonts.get(&[], 11.0, 700, false, false, false, false);
    let main_font = fonts.get(&[], 13.5, 700, false, false, false, false);
    let phon_font = fonts.get(&[], 11.5, 400, true, false, false, false);
    let pos_font = fonts.get(&[], 11.0, 700, true, false, false, false);
    let term_font = fonts.get(&[], 12.0, 400, false, false, false, false);

    let has_lang = !tip.src_lang.is_empty() || !tip.dst_lang.is_empty();
    let lang_line = if has_lang {
        format!("{} → {}", tip.src_lang.to_ascii_uppercase(), tip.dst_lang.to_ascii_uppercase())
    } else {
        String::new()
    };

    let (mw, mh) = measure_wrapped_h(c, tip.text, main_font, max_tw);
    let (lw, lh) = if has_lang { measure_wrapped_h(c, &lang_line, head_font, max_tw) } else { (0, 0) };
    let (pw, ph) = if !tip.phonetic.is_empty() {
        measure_wrapped_h(c, tip.phonetic, phon_font, max_tw)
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
        let (_, pos_h) = measure_wrapped_h(c, pos, pos_font, max_tw);
        let (tw, th) = measure_wrapped_h(c, &joined, term_font, max_tw);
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
    let shadow_rc = RECT { left: x, top: y + 3, right: x + bw, bottom: y + bh + 3 };
    let box_rc = RECT { left: x, top: y, right: x + bw, bottom: y + bh };

    let (bg, border, fg_main, fg_muted, fg_accent, div_col) = if tip.dark {
        let bdr = if tip.error { 0xffd9_534f } else { 0xff3d_414a };
        let acc: u32 = if tip.error { 0xffff_7b72 } else { 0xff7a_b4ff };
        (0xf51c_1e24, bdr, Color { r: 242, g: 244, b: 248, a: 255 }, Color { r: 168, g: 174, b: 186, a: 255 }, acc, 0xff32_363f)
    } else {
        let bdr = if tip.error { 0xffd9_3025 } else { 0xffd0_d7de };
        let acc: u32 = if tip.error { 0xffb4_2318 } else { 0xff0b_57d0 };
        (0xf8ff_ffff, bdr, Color { r: 28, g: 32, b: 38, a: 255 }, Color { r: 96, g: 102, b: 112, a: 255 }, acc, 0xffe4_e7ec)
    };
    let accent_color = Color {
        r: ((fg_accent >> 16) & 0xff) as u8,
        g: ((fg_accent >> 8) & 0xff) as u8,
        b: (fg_accent & 0xff) as u8,
        a: 255,
    };

    c.round(&shadow_rc, 8, if tip.dark { 0x6600_0000 } else { 0x2600_0000 });
    c.round(&box_rc, 8, bg);
    c.ring(&box_rc, 8, 1, border, border);

    let clip_st = c.save_state();
    c.clip_round(&box_rc, 8);
    let mut cy = box_rc.top + pad_y;
    let lx = box_rc.left + pad_x;
    let rx = box_rc.right - pad_x;
    if has_lang {
        draw_text_flags(
            c,
            &lang_line,
            &RECT { left: lx, top: cy, right: rx, bottom: cy + lh },
            head_font,
            accent_color,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
        );
        cy += lh + 4;
    }
    draw_text_flags(
        c,
        tip.text,
        &RECT { left: lx, top: cy, right: rx, bottom: cy + mh },
        main_font,
        fg_main,
        DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX,
    );
    cy += mh;
    if ph > 0 {
        cy += 2;
        draw_text_flags(
            c,
            tip.phonetic,
            &RECT { left: lx, top: cy, right: rx, bottom: cy + ph },
            phon_font,
            fg_muted,
            DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX,
        );
        cy += ph;
    }
    if !dict_rows.is_empty() {
        cy += 4;
        c.shade(&RECT { left: lx, top: cy, right: rx, bottom: cy + 1 }, div_col);
        cy += 5;
        for (pos, joined, pos_h, th) in dict_rows {
            if cy + pos_h > box_rc.bottom - 4 {
                break;
            }
            draw_text_flags(
                c,
                &pos,
                &RECT { left: lx, top: cy, right: rx, bottom: cy + pos_h },
                pos_font,
                accent_color,
                DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
            );
            cy += pos_h;
            if cy + th > box_rc.bottom - 2 {
                break;
            }
            draw_text_flags(
                c,
                &joined,
                &RECT { left: lx, top: cy, right: rx, bottom: cy + th },
                term_font,
                fg_main,
                DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX,
            );
            cy += th + 4;
        }
    }
    c.restore_state(clip_st);
}

pub fn render_inspector_overlay_with_ime(
    c: &Canvas,
    ov: &InspectorOverlay<'_>,
    ime_preedit: Option<&str>,
    vw: i32,
    vh: i32,
    fonts: &mut FontCache,
) {
    if vw < 160 || vh < 160 {
        return;
    }
    let dock_h = if ov.height > 0 { ov.height } else { 220 }.clamp(120, vh / 2);
    let top = (vh - dock_h).max(0);
    let panel = RECT { left: 0, top, right: vw, bottom: vh };

    let (bg, header_bg, border, fg, fg_muted, fg_warn, fg_err, input_bg) = if ov.dark {
        (
            0xff18_1a20,
            0xff20_232b,
            0xff34_3944,
            Color { r: 228, g: 232, b: 240, a: 255 },
            Color { r: 148, g: 156, b: 170, a: 255 },
            Color { r: 245, g: 196, b: 81, a: 255 },
            Color { r: 248, g: 113, b: 113, a: 255 },
            0xff12_1419,
        )
    } else {
        (
            0xfff8_f9fb,
            0xffed_f0f4,
            0xffd0_d7de,
            Color { r: 30, g: 34, b: 40, a: 255 },
            Color { r: 95, g: 102, b: 112, a: 255 },
            Color { r: 176, g: 112, b: 0, a: 255 },
            Color { r: 196, g: 43, b: 43, a: 255 },
            0xffff_ffff,
        )
    };

    c.shade(&panel, bg);
    c.shade(&RECT { left: 0, top, right: vw, bottom: top + 26 }, header_bg);
    c.shade(&RECT { left: 0, top, right: vw, bottom: top + 1 }, border);
    c.shade(&RECT { left: 0, top: top + 25, right: vw, bottom: top + 26 }, border);

    let ui_font = fonts.get(&[], 11.5, 400, false, false, false, false);
    let mono_font = fonts.get(&[], 11.5, 400, false, true, false, false);
    let net_label = format!("Network ({})", ov.network.len());
    draw_text_flags(
        c,
        ov.dom_summary,
        &RECT { left: 10, top, right: (vw * 3 / 5).max(120), bottom: top + 25 },
        ui_font,
        fg,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    draw_text_flags(
        c,
        &net_label,
        &RECT { left: vw * 3 / 5 + 10, top, right: vw - 10, bottom: top + 25 },
        ui_font,
        fg_muted,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );

    let split_x = (vw * 3 / 5).max(100);
    let body_top = top + 26;
    let repl_h = 28;
    let body_bot = (vh - repl_h).max(body_top);
    c.shade(&RECT { left: split_x, top, right: split_x + 1, bottom: body_bot }, border);

    let row_h = 18;
    let max_rows = ((body_bot - body_top - 4) / row_h).max(0) as usize;
    let console_start = ov.console.len().saturating_sub(max_rows);
    for (i, (level, msg)) in ov.console.iter().skip(console_start).enumerate() {
        let ry = body_top + 2 + i as i32 * row_h;
        let col = match *level {
            1 => fg_warn,
            2 => fg_err,
            _ => fg,
        };
        draw_text_flags(
            c,
            msg,
            &RECT { left: 10, top: ry, right: split_x - 8, bottom: ry + row_h },
            mono_font,
            col,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }

    let net_start = ov.network.len().saturating_sub(max_rows);
    for (i, (status, url, bytes)) in ov.network.iter().skip(net_start).enumerate() {
        let ry = body_top + 2 + i as i32 * row_h;
        let scol = if *status >= 400 || *status == 0 { fg_err } else if *status >= 300 { fg_warn } else { fg_muted };
        let line = format!("{}  {}  {}B", status, url, bytes);
        draw_text_flags(
            c,
            &line,
            &RECT { left: split_x + 10, top: ry, right: vw - 10, bottom: ry + row_h },
            mono_font,
            scol,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }

    let repl_rc = RECT { left: 0, top: body_bot, right: vw, bottom: vh };
    c.shade(&repl_rc, input_bg);
    c.shade(&RECT { left: 0, top: body_bot, right: vw, bottom: body_bot + 1 }, border);
    let prompt_col = if ov.dark {
        Color { r: 122, g: 180, b: 255, a: 255 }
    } else {
        Color { r: 11, g: 87, b: 208, a: 255 }
    };
    draw_text_flags(
        c,
        ">",
        &RECT { left: 10, top: body_bot, right: 24, bottom: vh },
        mono_font,
        prompt_col,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    let repl_text_rc = RECT { left: 26, top: body_bot, right: vw - 12, bottom: vh };
    if let Some(pre_s) = ime_preedit.filter(|s| !s.is_empty()) {
        let pre_font = fonts.get_for_text(&[], 11.5, 400, false, true, false, false, pre_s);
        let rw = measure_text_wh(c, ov.repl_input, mono_font).0;
        let (pw, ph) = measure_text_wh(c, pre_s, pre_font);
        let avail = (repl_text_rc.right - repl_text_rc.left).max(0);
        let scroll_off = single_line_scroll_off(rw + pw, avail);
        let st = c.save_state();
        c.clip_rect(repl_text_rc.left, repl_text_rc.top, avail, (repl_text_rc.bottom - repl_text_rc.top).max(0));
        let base_x = repl_text_rc.left - scroll_off;
        if !ov.repl_input.is_empty() {
            draw_text_raw(c, ov.repl_input, &RECT { left: base_x, ..repl_text_rc }, mono_font, fg);
        }
        let pre_x = base_x + rw;
        draw_text_raw(c, pre_s, &RECT { left: pre_x, ..repl_text_rc }, pre_font, fg);
        if pw > 0 {
            let ul_y = ((repl_text_rc.top + repl_text_rc.bottom + ph) / 2)
                .clamp(repl_text_rc.top, repl_text_rc.bottom - 2);
            c.shade(&RECT { left: pre_x, top: ul_y, right: pre_x + pw, bottom: ul_y + 1 }, 0xff0b_57d0);
        }
        c.restore_state(st);
    } else {
        draw_text_flags(
            c,
            ov.repl_input,
            &repl_text_rc,
            mono_font,
            fg,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }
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

fn measure_text_wh_dc(dc: HDC, text: &str, font: HFONT) -> (i32, i32) {
    if text.is_empty() || dc.is_invalid() {
        return (0, 0);
    }
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT::default();
    unsafe {
        let old = SelectObject(dc, font.into());
        DrawTextW(dc, &mut buf, &mut rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
    }
    (rc.right.max(0), rc.bottom.max(0))
}

fn measure_text_wh(c: &Canvas, text: &str, font: HFONT) -> (i32, i32) {
    measure_text_wh_dc(c.dc, text, font)
}

#[inline]
fn input_line_h(dc: HDC, font: HFONT, font_px: f32) -> i32 {
    measure_text_wh_dc(dc, "Ag", font).1.max((font_px * 1.2).round() as i32)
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

fn nearest_char_in_line(dc: HDC, line_text: &str, font: HFONT, target_x: i32) -> usize {
    if target_x <= 0 || line_text.is_empty() {
        return 0;
    }
    let mut offsets: Vec<usize> = line_text.char_indices().map(|(i, _)| i).collect();
    offsets.push(line_text.len());
    let n = offsets.len() - 1;
    let full_w = measure_text_wh_dc(dc, line_text, font).0;
    if target_x >= full_w {
        return n;
    }
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let w = measure_text_wh_dc(dc, &line_text[..offsets[mid]], font).0;
        if w < target_x {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return 0;
    }
    let w_prev = measure_text_wh_dc(dc, &line_text[..offsets[lo - 1]], font).0;
    let w_cur = measure_text_wh_dc(dc, &line_text[..offsets[lo]], font).0;
    if (target_x - w_prev) <= (w_cur - target_x) {
        lo - 1
    } else {
        lo
    }
}

fn draw_caret_bar(c: &Canvas, x: i32, top: i32, bottom: i32) {
    if bottom <= top {
        return;
    }
    c.shade(&RECT { left: x, top, right: x + 1, bottom }, 0xff11_1111);
    c.shade(&RECT { left: x + 1, top, right: x + 2, bottom }, 0x8011_1111);
}

struct VisualLine {
    text: String,
    char_start: usize,
    char_end: usize,
    hard_break_end: usize,
    is_soft_wrap: bool,
}

fn wrap_textarea_lines_dc(dc: HDC, text: &str, font: HFONT, max_w: i32) -> Vec<VisualLine> {
    let mut out = Vec::new();
    let mut char_off = 0usize;
    for raw_line in text.split('\n') {
        let vis = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let raw_chars = raw_line.chars().count();
        let vis_chars = vis.chars().count();
        let para_hard_end = char_off + raw_chars;
        if vis.is_empty() || max_w <= 8 || measure_text_wh_dc(dc, vis, font).0 <= max_w {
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
                if measure_text_wh_dc(dc, rem, font).0 <= max_w {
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
                    if measure_text_wh_dc(dc, &rem[..offsets[mid]], font).0 <= max_w {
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

fn wrap_textarea_lines(c: &Canvas, text: &str, font: HFONT, max_w: i32) -> Vec<VisualLine> {
    wrap_textarea_lines_dc(c.dc, text, font, max_w)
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
        let mut fc = cell.borrow_mut();
        let font = fc.get_for_text(families, font_px, weight, italic, mono, false, false, text);
        let dc = fc.scratch_dc;
        let inner_w = (box_w.round() as i32 - 16).max(0);
        if !multiline {
            let caret_x = measure_text_wh_dc(dc, char_prefix(text, cpos), font).0;
            let scroll_off = single_line_scroll_off(caret_x, inner_w);
            let target_x = (rel_x.round() as i32 - 8) + scroll_off;
            return nearest_char_in_line(dc, text, font, target_x).min(total_chars);
        }
        let inner_h = (box_h.round() as i32 - 12).max(0);
        let line_h = input_line_h(dc, font, font_px).max(1);
        let vis_lines = wrap_textarea_lines_dc(dc, text, font, inner_w);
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
        let mut col = nearest_char_in_line(dc, &vl.text, font, target_x);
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
        let mut fc = cell.borrow_mut();
        let font = fc.get_for_text(families, font_px, weight, italic, mono, false, false, text);
        let dc = fc.scratch_dc;
        let inner_w = (box_w.round() as i32 - 16).max(0);
        let vis_lines = wrap_textarea_lines_dc(dc, text, font, inner_w);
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
        let cur_x = measure_text_wh_dc(dc, char_prefix(&cur_vl.text, cur_col), font).0;
        let dst_vl = &vis_lines[target_li];
        let mut dst_col = nearest_char_in_line(dc, &dst_vl.text, font, cur_x);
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
        let mut fc = cell.borrow_mut();
        let font = fc.get_for_text(families, font_px, weight, italic, mono, false, false, text);
        let dc = fc.scratch_dc;
        let inner_w = (box_w.round() as i32 - 16).max(0);
        let vis_lines = wrap_textarea_lines_dc(dc, text, font, inner_w);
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
        let mut fc = cell.borrow_mut();
        let font = fc.get_for_text(families, font_px, weight, italic, mono, false, false, text);
        let dc = fc.scratch_dc;
        let line_h = input_line_h(dc, font, font_px);
        if multiline {
            let inner_left = 8;
            let inner_top = 6;
            let inner_w = (box_w.round() as i32 - 16).max(0);
            let inner_h = (box_h.round() as i32 - 12).max(0);
            let vis_lines = wrap_textarea_lines_dc(dc, text, font, inner_w);
            let li = find_caret_visual_line(&vis_lines, cpos);
            let scroll_y = textarea_scroll_y(li, line_h, inner_h);
            let vl = &vis_lines[li];
            let col = cpos.saturating_sub(vl.char_start).min(vl.text.chars().count());
            let cx = (inner_left + measure_text_wh_dc(dc, char_prefix(&vl.text, col), font).0)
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
            let caret_x = measure_text_wh_dc(dc, char_prefix(text, cpos), font).0;
            let scroll_off = single_line_scroll_off(caret_x, inner_w);
            let cx = (inner_left + caret_x - scroll_off)
                .clamp(inner_left, (inner_left + inner_w - 2).max(inner_left));
            (cx as f32, cy_bot as f32)
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_input_box(
    c: &Canvas,
    env: &PaintEnv<'_>,
    b: &LayoutBox,
    value: &str,
    placeholder: &str,
    password: bool,
    focused: bool,
    multiline: bool,
    input_kind: u8,
    r: &RECT,
    rad: i32,
    fonts: &mut FontCache,
) {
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
        let thumb_d = (r.bottom - r.top - 8).clamp(12, 18);
        let thumb_r = thumb_d / 2;
        let cy = (r.top + r.bottom) / 2;
        let track_l = r.left + thumb_r;
        let track_r = (r.right - thumb_r).max(track_l + 4);
        let track = RECT { left: track_l, top: cy - 3, right: track_r, bottom: cy + 3 };
        c.round(&track, 3, 0xffd0_d7de);
        let thumb_cx = track_l + ((track_r - track_l) as f32 * ratio).round() as i32;
        if thumb_cx > track_l {
            let fill_rc = RECT { left: track_l, top: cy - 3, right: thumb_cx.min(track_r), bottom: cy + 3 };
            c.round(&fill_rc, 3, 0xff0b_57d0);
        }
        let knob = RECT {
            left: thumb_cx - thumb_r,
            top: cy - thumb_r,
            right: thumb_cx - thumb_r + thumb_d,
            bottom: cy - thumb_r + thumb_d,
        };
        if focused {
            let halo = RECT {
                left: knob.left - 2,
                top: knob.top - 2,
                right: knob.right + 2,
                bottom: knob.bottom + 2,
            };
            c.round(&halo, thumb_r + 2, 0x330b_57d0);
        }
        c.round(&knob, thumb_r, 0xff0b_57d0);
        c.ring(&knob, thumb_r, 1, 0xffff_ffff, 0xffff_ffff);
        return;
    }
    if input_kind == 2 {
        let border = if focused { 0xff0b_57d0 } else { 0xff88_8892 };
        let cr = rad.max(4);
        c.round(r, cr, 0xffff_ffff);
        c.ring(r, cr, if focused { 2 } else { 1 }, border, border);
        let inset = 4;
        let swatch = RECT {
            left: r.left + inset,
            top: r.top + inset,
            right: (r.right - inset).max(r.left + inset + 2),
            bottom: (r.bottom - inset).max(r.top + inset + 2),
        };
        let col = parse_color(value.trim()).unwrap_or(Color::BLACK);
        let sr = (cr - 2).max(2);
        c.round(&swatch, sr, col.argb());
        c.ring(&swatch, sr, 1, 0x2200_0000, 0x2200_0000);
        return;
    }
    if input_kind == 3 {
        let border = if focused { 0xff0b_57d0 } else { 0xff88_8892 };
        let cr = rad.max(4);
        c.round(r, cr, 0xffff_ffff);
        c.ring(r, cr, if focused { 2 } else { 1 }, border, border);
        let clip_st = c.save_state();
        c.clip_rect(r.left + 1, r.top + 1, (r.right - r.left - 2).max(0), (r.bottom - r.top - 2).max(0));
        let btn_label = "Choose File";
        let font_size = (b.style.font_size * 0.92).clamp(10.0, 18.0);
        let btn_font = fonts.get_for_text(
            &b.style.font_family,
            font_size,
            500,
            false,
            false,
            false,
            false,
            btn_label,
        );
        let (btw, _) = measure_text_wh(c, btn_label, btn_font);
        let pad_v = 3;
        let btn_w = (btw + 16).min(((r.right - r.left) - 10).max(40));
        let btn_r = RECT {
            left: r.left + 3,
            top: r.top + pad_v,
            right: (r.left + 3 + btn_w).min(r.right - 3),
            bottom: (r.bottom - pad_v).max(r.top + pad_v + 4),
        };
        let pill_rad = ((btn_r.bottom - btn_r.top) / 2).clamp(3, 12);
        c.round(&btn_r, pill_rad, 0xffef_f1f5);
        c.ring(&btn_r, pill_rad, 1, 0xffb8_bec8, 0xffb8_bec8);
        draw_text_raw_center(c, btn_label, &btn_r, btn_font, Color { r: 30, g: 34, b: 42, a: 255 });

        let fname = value
            .strip_prefix("Choose File · ")
            .filter(|s| !s.is_empty());
        let (name_text, name_col) = match fname {
            Some(f) => (f, Color { r: 24, g: 28, b: 36, a: 255 }),
            None => ("No file chosen", Color { r: 120, g: 124, b: 134, a: 255 }),
        };
        let name_r = RECT {
            left: btn_r.right + 8,
            top: r.top + 2,
            right: (r.right - 6).max(btn_r.right + 8),
            bottom: r.bottom - 2,
        };
        if name_r.right > name_r.left {
            let name_font = fonts.get_for_text(
                &b.style.font_family,
                font_size,
                400,
                false,
                false,
                false,
                false,
                name_text,
            );
            draw_text_flags(
                c,
                name_text,
                &name_r,
                name_font,
                name_col,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
        c.restore_state(clip_st);
        return;
    }

    let border = if focused { 0xff0b_57d0 } else { 0xff88_8892 };
    c.round(r, 4, 0xffff_ffff);
    c.ring(r, 4, if focused { 2 } else { 1 }, border, border);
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
    let fg = if showing_placeholder {
        Color { r: 130, g: 130, b: 140, a: 255 }
    } else {
        Color::BLACK
    };
    let font_sample = if let Some(pre) = ime_pre {
        if disp.is_empty() { pre } else { disp }
    } else if value.is_empty() {
        placeholder
    } else {
        disp
    };
    let font = fonts.get_for_text(
        &b.style.font_family,
        b.style.font_size,
        b.style.font_weight,
        b.style.font_italic,
        b.style.font_mono,
        false,
        false,
        font_sample,
    );
    let inner = if multiline {
        RECT { left: r.left + 8, top: r.top + 6, right: r.right - 8, bottom: r.bottom - 6 }
    } else {
        RECT { left: r.left + 8, top: r.top + 2, right: r.right - 8, bottom: r.bottom - 2 }
    };
    let inner_w = inner.right - inner.left;
    let inner_h = inner.bottom - inner.top;
    if inner_w <= 0 || inner_h <= 0 {
        return;
    }
    let line_h = input_line_h(c.dc, font, b.style.font_size);
    let clip_st = c.save_state();
    c.clip_rect(inner.left, inner.top, inner_w, inner_h);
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
        let render_font = if ime_pre.is_some() {
            fonts.get_for_text(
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
            font
        };
        let vis_lines = wrap_textarea_lines(c, render_text, render_font, inner_w);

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
            let ly = inner.top + li as i32 * line_h - scroll_y;
            let lb = ly + line_h;
            if lb <= inner.top || ly >= inner.bottom {
                continue;
            }
            let vis_len = vl.text.chars().count();
            let clip_top = ly.max(inner.top);
            let clip_bot = lb.min(inner.bottom);
            if !showing_placeholder {
                if let Some((lo, hi)) = sel {
                    if lo <= vl.hard_break_end && hi >= vl.char_start {
                        let s_lo = lo.saturating_sub(vl.char_start).min(vis_len);
                        let s_hi = hi.saturating_sub(vl.char_start).min(vis_len);
                        let sx1 = (inner.left + measure_text_wh(c, char_prefix(&vl.text, s_lo), render_font).0)
                            .clamp(inner.left, inner.right);
                        let mut sx2 = (inner.left + measure_text_wh(c, char_prefix(&vl.text, s_hi), render_font).0)
                            .clamp(inner.left, inner.right);
                        if !vl.is_soft_wrap && hi > vl.hard_break_end && sx2 == sx1 {
                            sx2 = (sx1 + 6).min(inner.right);
                        }
                        if sx2 > sx1 {
                            c.shade(&RECT { left: sx1, top: clip_top, right: sx2, bottom: clip_bot }, 0x4d33_99ff);
                        }
                    }
                }
            }
            if !vl.text.is_empty() {
                let line_rc = RECT { left: inner.left, top: ly, right: inner.right, bottom: lb };
                draw_text_flags(
                    c,
                    &vl.text,
                    &line_rc,
                    render_font,
                    fg,
                    DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            if let Some((p_lo, p_hi)) = pre_range {
                let u_lo = p_lo.saturating_sub(vl.char_start).min(vis_len);
                let u_hi = p_hi.saturating_sub(vl.char_start).min(vis_len);
                if u_hi > u_lo {
                    let ux1 = inner.left + measure_text_wh(c, char_prefix(&vl.text, u_lo), render_font).0;
                    let ux2 = inner.left + measure_text_wh(c, char_prefix(&vl.text, u_hi), render_font).0;
                    let ul_y = (lb - 2).clamp(inner.top, inner.bottom - 1);
                    if ux2 > ux1 {
                        c.shade(&RECT { left: ux1, top: ul_y, right: ux2, bottom: ul_y + 1 }, 0xff0b_57d0);
                    }
                }
            }
            if caret_line_idx == Some(li) {
                let col = if showing_placeholder {
                    0
                } else {
                    eff_cpos.saturating_sub(vl.char_start).min(vis_len)
                };
                let cx = (inner.left + measure_text_wh(c, char_prefix(&vl.text, col), render_font).0)
                    .clamp(inner.left, (inner.right - 2).max(inner.left));
                caret_pos = Some((cx, clip_top, clip_bot));
            }
        }
    } else {
        let ch_h = line_h.min(inner_h.max(4));
        let cy_top = inner.top + ((inner_h - ch_h) / 2).max(0);
        let cy_bot = (cy_top + ch_h).min(inner.bottom);

        if let Some(ic) = active_caret {
            let total_chars = disp.chars().count();
            let cpos = ic.caret.min(total_chars);
            if let Some(pre) = ime_pre {
                let split_byte = disp.char_indices().nth(cpos).map_or(disp.len(), |(i, _)| i);
                let before = &disp[..split_byte];
                let after = &disp[split_byte..];
                let pre_font = fonts.get_for_text(
                    &b.style.font_family,
                    b.style.font_size,
                    b.style.font_weight,
                    b.style.font_italic,
                    b.style.font_mono,
                    false,
                    false,
                    pre,
                );
                let before_w = measure_text_wh(c, before, font).0;
                let pre_w = measure_text_wh(c, pre, pre_font).0;
                let caret_x = before_w + pre_w;
                let scroll_off = single_line_scroll_off(caret_x, inner_w);
                let base_x = inner.left - scroll_off;
                if !before.is_empty() {
                    let brc = RECT { left: base_x, top: inner.top, right: inner.right, bottom: inner.bottom };
                    draw_text_raw(c, before, &brc, font, Color::BLACK);
                }
                let pre_x = base_x + before_w;
                let prc = RECT { left: pre_x, top: inner.top, right: inner.right, bottom: inner.bottom };
                draw_text_raw(c, pre, &prc, pre_font, Color::BLACK);
                if pre_w > 0 {
                    let ul_y = (cy_bot - 1).clamp(inner.top, inner.bottom - 1);
                    c.shade(&RECT { left: pre_x, top: ul_y, right: pre_x + pre_w, bottom: ul_y + 1 }, 0xff0b_57d0);
                }
                if !after.is_empty() {
                    let arc = RECT { left: pre_x + pre_w, top: inner.top, right: inner.right, bottom: inner.bottom };
                    draw_text_raw(c, after, &arc, font, Color::BLACK);
                }
                let cx = (inner.left + caret_x - scroll_off)
                    .clamp(inner.left, (inner.right - 2).max(inner.left));
                caret_pos = Some((cx, cy_top, cy_bot));
            } else {
                let caret_x = measure_text_wh(c, char_prefix(disp, cpos), font).0;
                let scroll_off = single_line_scroll_off(caret_x, inner_w);
                if let Some(anchor) = ic.sel_anchor {
                    let a = anchor.min(total_chars);
                    if a != cpos {
                        let (lo, hi) = (a.min(cpos), a.max(cpos));
                        let x1 = (inner.left + measure_text_wh(c, char_prefix(disp, lo), font).0 - scroll_off)
                            .clamp(inner.left, inner.right);
                        let x2 = (inner.left + measure_text_wh(c, char_prefix(disp, hi), font).0 - scroll_off)
                            .clamp(inner.left, inner.right);
                        if x2 > x1 {
                            c.shade(&RECT { left: x1, top: cy_top, right: x2, bottom: cy_bot }, 0x4d33_99ff);
                        }
                    }
                }
                let shown = if value.is_empty() { placeholder } else { disp };
                let text_rc = RECT {
                    left: inner.left - scroll_off,
                    top: inner.top,
                    right: inner.right,
                    bottom: inner.bottom,
                };
                draw_text_raw(c, shown, &text_rc, font, fg);
                let cx = (inner.left + caret_x - scroll_off)
                    .clamp(inner.left, (inner.right - 2).max(inner.left));
                caret_pos = Some((cx, cy_top, cy_bot));
            }
        } else {
            let shown = if value.is_empty() { placeholder } else { disp };
            draw_text_raw(c, shown, &inner, font, fg);
        }
    }
    if let Some((cx, ct, cb)) = caret_pos {
        draw_caret_bar(c, cx, ct, cb);
    }
    c.restore_state(clip_st);
}

fn draw_text_flags(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color, flags: DRAW_TEXT_FORMAT) {
    if col.a == 0 {
        return;
    }
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    if buf.is_empty() {
        return;
    }
    let eff_flags = if (flags.0 & DT_END_ELLIPSIS.0) != 0 {
        flags
    } else {
        flags | DT_NOCLIP
    };
    let mut rc = *r;
    unsafe {
        let old = SelectObject(c.dc, font.into());
        SetBkMode(c.dc, TRANSPARENT);
        SetTextColor(c.dc, crate::gfx::cr(col.rgb()));
        DrawTextW(c.dc, &mut buf, &mut rc, eff_flags);
        SelectObject(c.dc, old);
    }
}

fn draw_text_raw(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color) {
    draw_text_flags(c, s, r, font, col, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
}

fn draw_text_raw_center(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color) {
    draw_text_flags(c, s, r, font, col, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass4_wave1b_input_caret_wrap_scroll_and_radius_pct() {
        let mut st = ComputedStyle::default();
        st.border_radius_pct = Some(50.0);
        assert!((effective_border_radius(&st, 80.0, 40.0) - 20.0).abs() < 0.01);
        st.border_radius_pct = None;
        st.border_radius = 12.0;
        assert!((effective_border_radius(&st, 80.0, 40.0) - 12.0).abs() < 0.01);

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
        let (_, _, px) = rasterize_svg(&xml, 16, 16).expect("d2d rasterize cross-svg use");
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
}
