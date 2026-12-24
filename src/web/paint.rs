use crate::gfx::{Canvas, Image, Surface};
use crate::web::css::{BackgroundImage, Color, GradientStop, Overflow, Position, TextDeco};
use crate::web::dom::{CanvasBuffer, NodeId};
use crate::web::font::WebFontRegistry;
use crate::web::layout::{
    collect_stacking_layers, is_promoted_child, sticky_delta, BoxKind, LayoutBox, Mat2D, RectF,
    TextMetrics,
};
use crate::web::os_d2d::{
    draw_linear_gradient_bgra, draw_radial_gradient_bgra, draw_rounded_shadow_bgra, rasterize_svg,
    DWriteTextMeasurer,
};
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use windows::core::HSTRING;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, DrawTextW, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT,
    DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_TOP, DT_VCENTER, DT_WORDBREAK, FW_BOLD, FW_NORMAL, HDC, HFONT, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};

const MAX_D2D_DIM: u32 = 2048;
const MAX_RASTER_CACHE: usize = 128;

pub struct GdiMetrics<'a> {
    dc: HDC,
    webfonts: &'a WebFontRegistry,
    fonts: RefCell<HashMap<(String, u16, bool, bool), HFONT>>,
}

impl<'a> GdiMetrics<'a> {
    pub fn new(webfonts: &'a WebFontRegistry) -> Self {
        Self {
            dc: unsafe { CreateCompatibleDC(None) },
            webfonts,
            fonts: RefCell::new(HashMap::new()),
        }
    }
}

impl Drop for GdiMetrics<'_> {
    fn drop(&mut self) {
        unsafe {
            for (_, f) in self.fonts.get_mut().drain() {
                let _ = DeleteObject(f.into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

impl TextMetrics for GdiMetrics<'_> {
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
        let face = resolve_face(self.webfonts, families, mono, bold, italic);
        let key = (face, font_px.round().clamp(8.0, 96.0) as u16, bold, italic);
        let font = {
            let mut cache = self.fonts.borrow_mut();
            *cache.entry(key.clone()).or_insert_with(|| unsafe {
                make_font(&key.0, key.1 as f32, key.2, key.3, false, false)
            })
        };
        unsafe {
            let old = SelectObject(self.dc, font.into());
            let mut buf: Vec<u16> = text.encode_utf16().collect();
            let mut r = RECT::default();
            DrawTextW(self.dc, &mut buf, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(self.dc, old);
            (r.right.max(0) as f32, r.bottom.max(font_px as i32) as f32)
        }
    }
}

pub struct SmartMetrics<'a> {
    gdi: GdiMetrics<'a>,
    dw: Option<DWriteTextMeasurer>,
}

impl<'a> SmartMetrics<'a> {
    pub fn new(webfonts: &'a WebFontRegistry) -> Self {
        Self {
            gdi: GdiMetrics::new(webfonts),
            dw: DWriteTextMeasurer::new(),
        }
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
        let has_webfont = families
            .iter()
            .any(|fam| self.gdi.webfonts.resolve(fam, bold, italic).is_some());
        if has_webfont {
            return self.gdi.measure(text, font_px, bold, italic, mono, families);
        }
        if let Some(ref dw) = self.dw {
            let (w, h) = dw.measure(text, font_px, bold, italic, mono, families);
            if w > 0.0 || text.is_empty() {
                return (w, h);
            }
        }
        self.gdi.measure(text, font_px, bold, italic, mono, families)
    }
}

fn resolve_face(
    webfonts: &WebFontRegistry,
    families: &[String],
    mono: bool,
    bold: bool,
    italic: bool,
) -> String {
    for fam in families {
        if let Some(gdi) = webfonts.resolve(fam, bold, italic) {
            return gdi.to_string();
        }
    }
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
            _ => return fam.trim().to_string(),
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
    bold: bool,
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
        if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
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

pub struct FontCache {
    pub webfonts: WebFontRegistry,
    fonts: HashMap<(String, u16, bool, bool, bool, bool), HFONT>,
    svg_cache: HashMap<(u64, u32, u32), (u32, u32, Vec<u32>)>,
    grad_cache: HashMap<(u64, u32, u32), Vec<u32>>,
    shadow_cache: HashMap<(u64, u32, u32), (u32, u32, Vec<u32>)>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self {
            webfonts: WebFontRegistry::default(),
            fonts: HashMap::new(),
            svg_cache: HashMap::new(),
            grad_cache: HashMap::new(),
            shadow_cache: HashMap::new(),
        }
    }
}

impl FontCache {
    pub fn get(
        &mut self,
        families: &[String],
        px: f32,
        bold: bool,
        italic: bool,
        mono: bool,
        underline: bool,
        strike: bool,
    ) -> HFONT {
        let face = resolve_face(&self.webfonts, families, mono, bold, italic);
        let key = (face, px.round().clamp(8.0, 96.0) as u16, bold, italic, underline, strike);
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
        }
    }

    pub fn clear_all(&mut self) {
        self.clear_hfonts();
        self.svg_cache.clear();
        self.grad_cache.clear();
        self.shadow_cache.clear();
        self.webfonts.clear();
    }
}

impl Drop for FontCache {
    fn drop(&mut self) {
        self.clear_hfonts();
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
}

struct PaintEnv<'a> {
    images: &'a HashMap<String, Rc<Image>>,
    vw: f32,
    vh: f32,
    canvases: Option<&'a HashMap<NodeId, CanvasBuffer>>,
    media_states: Option<&'a HashMap<NodeId, (bool, f64, f64, bool)>>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_page_ext(
    c: &Canvas,
    root: &LayoutBox,
    images: &HashMap<String, Rc<Image>>,
    vw: i32,
    vh: i32,
    scroll_x: f32,
    scroll_y: f32,
    total_w: f32,
    total_h: f32,
    selection: Option<(f32, f32)>,
    find_matches: &[(RectF, bool)],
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

    if let Some((y1, y2)) = selection {
        let (lo, hi) = ((y1.min(y2) - scroll_y) as i32, (y1.max(y2) - scroll_y) as i32);
        let sr = RECT {
            left: 0,
            top: lo.max(0),
            right: vw,
            bottom: hi.min(vh),
        };
        if sr.bottom > sr.top {
            c.shade(&sr, 0x3333_99ff);
        }
    }

    let env = PaintEnv {
        images,
        vw: vw as f32,
        vh: vh as f32,
        canvases,
        media_states,
    };
    paint_box(c, &env, root, scroll_x, scroll_y, 0.0, true, fonts);

    for &(m, active) in find_matches {
        let mr = RECT {
            left: (m.x - scroll_x).round() as i32,
            top: (m.y - scroll_y).round() as i32,
            right: (m.x + m.w - scroll_x).round() as i32,
            bottom: (m.y + m.h - scroll_y).round() as i32,
        };
        if mr.right > 0 && mr.left < vw && mr.bottom > 0 && mr.top < vh && mr.right > mr.left && mr.bottom > mr.top {
            c.round(&mr, 2, if active { 0xccff_9800 } else { 0x88ff_e066 });
        }
    }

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
        draw_find_bar(c, fb, vw, vh, has_v, fonts);
    }
    if let Some(tip) = quick_tip {
        draw_quick_tip(c, tip, vw, vh, fonts);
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
    as_sc: bool,
    fonts: &mut FontCache,
) {
    if b.style.opacity <= 0.001 {
        return;
    }
    let is_fixed = b.style.position == Position::Fixed;
    let (eff_sx, eff_sy, next_sticky) = if is_fixed {
        (0.0, 0.0, 0.0)
    } else {
        (scroll_x, scroll_y, sticky_off + sticky_delta(b, scroll_y))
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
                paint_box_contents(&tc, env, b, screen_rect, eff_sx, eff_sy, next_sticky, as_sc, fonts);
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

    paint_box_contents(c, env, b, screen_rect, eff_sx, eff_sy, next_sticky, as_sc, fonts);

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
    fonts: &mut FontCache,
) {
    let mut cur = sc;
    let mut sx = child_sx;
    let mut sy = child_sy;
    let mut st = sticky_off;
    let mut saved: Vec<(i32, u32)> = Vec::new();
    for &idx in &path[..path.len().saturating_sub(1)] {
        let Some(anc) = cur.children.get(idx) else {
            for s in saved.into_iter().rev() {
                c.restore_state(s);
            }
            return;
        };
        let (eff_sx, eff_sy, next_st) = if anc.style.position == Position::Fixed {
            (0.0, 0.0, 0.0)
        } else {
            (sx, sy, st + sticky_delta(anc, sy))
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
            let rad = anc.style.border_radius.round() as i32;
            let state = c.save_state();
            if rad > 0 {
                c.clip_round(&r, rad);
            } else {
                c.clip_rect(r.left, r.top, r.right - r.left, r.bottom - r.top);
            }
            saved.push(state);
        }
        sx = eff_sx + anc.scroll_x;
        sy = eff_sy + anc.scroll_y;
        st = next_st;
        cur = anc;
    }
    if let Some(&last) = path.last() {
        if let Some(target) = cur.children.get(last) {
            paint_box(c, env, target, sx, sy, st, target.style.is_stacking_context(), fonts);
        }
    }
    for s in saved.into_iter().rev() {
        c.restore_state(s);
    }
}

fn normalize_gradient_stops(stops: &[GradientStop]) -> Vec<(f32, u32, u8)> {
    if stops.is_empty() {
        return Vec::new();
    }
    let n = stops.len();
    let mut positions: Vec<Option<f32>> = stops.iter().map(|s| s.pos.map(|p| p.clamp(0.0, 1.0))).collect();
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
        let p = opt_p.unwrap_or(prev).clamp(prev, 1.0);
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
    let rad = b.style.border_radius.max(0.0);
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
                if fonts.shadow_cache.len() >= MAX_RASTER_CACHE {
                    fonts.shadow_cache.clear();
                }
                fonts.shadow_cache.insert(key, entry);
            }
        }
        if let Some((sw, sh_h, ref pixels)) = fonts.shadow_cache.get(&key) {
            let ox = sh.offset_x.round() as i32;
            let oy = sh.offset_y.round() as i32;
            let (dx, dy) = if inset {
                (r.left + ox, r.top + oy)
            } else {
                let pad_x = ((*sw as f32 - bw as f32) * 0.5).round() as i32;
                let pad_y = ((*sh_h as f32 - bh as f32) * 0.5).round() as i32;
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
                if rad > 0 {
                    c.image_round(img, r, rad);
                } else {
                    c.image(img, r);
                }
            }
        }
        BackgroundImage::LinearGradient { angle_deg, stops } => {
            let norm = normalize_gradient_stops(stops);
            if norm.is_empty() {
                return;
            }
            let rw = (bw as u32).clamp(1, MAX_D2D_DIM);
            let rh = (bh as u32).clamp(1, MAX_D2D_DIM);
            let radius = b.style.border_radius.max(0.0);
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
                    if fonts.grad_cache.len() >= MAX_RASTER_CACHE {
                        fonts.grad_cache.clear();
                    }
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
            let radius = b.style.border_radius.max(0.0);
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
                    if fonts.grad_cache.len() >= MAX_RASTER_CACHE {
                        fonts.grad_cache.clear();
                    }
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
            if rad > 0 {
                c.image_round(img, r, rad);
            } else {
                c.image(img, r);
            }
        }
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
        let font = fonts.get(&[], 11.0, false, false, false, false, false);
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
        let font = fonts.get(&[], 11.0, false, false, false, false, false);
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
    as_sc: bool,
    fonts: &mut FontCache,
) {
    let r = RECT {
        left: sr.x.round() as i32,
        top: sr.y.round() as i32,
        right: (sr.x + sr.w).round() as i32,
        bottom: (sr.y + sr.h).round() as i32,
    };
    let rad = b.style.border_radius.round() as i32;
    let is_bg_box = !matches!(b.kind, BoxKind::TextRun { .. } | BoxKind::Hr);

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
    if !matches!(b.kind, BoxKind::Hr) && (bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0) {
        let col = b.style.border_color.argb();
        if bw.top > 0.0 && bw.right > 0.0 && bw.bottom > 0.0 && bw.left > 0.0 {
            let t = bw.top.round().max(1.0) as i32;
            c.ring(&r, rad, t, col, col);
        } else {
            if bw.top > 0.0 {
                c.shade(&RECT { bottom: r.top + bw.top.round().max(1.0) as i32, ..r }, col);
            }
            if bw.bottom > 0.0 {
                c.shade(&RECT { top: r.bottom - bw.bottom.round().max(1.0) as i32, ..r }, col);
            }
            if bw.left > 0.0 {
                c.shade(&RECT { right: r.left + bw.left.round().max(1.0) as i32, ..r }, col);
            }
            if bw.right > 0.0 {
                c.shade(&RECT { left: r.right - bw.right.round().max(1.0) as i32, ..r }, col);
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
            let font = fonts.get(
                &b.style.font_family,
                b.style.font_size,
                b.style.font_bold,
                b.style.font_italic,
                b.style.font_mono,
                b.style.text_deco == TextDeco::Underline,
                b.style.text_deco == TextDeco::LineThrough,
            );
            draw_text_raw(c, text, &r, font, b.style.color);
        }
        BoxKind::Image { src, alt, .. } => {
            if let Some(img) = env.images.get(src) {
                if rad > 0 {
                    c.image_round(img, &r, rad);
                } else {
                    c.image(img, &r);
                }
            } else {
                c.ring(&r, 3, 1, 0xffcc_ccd2, 0xffcc_ccd2);
                if !alt.is_empty() {
                    let font = fonts.get(&[], 12.0, false, false, false, false, false);
                    draw_text_raw(c, alt, &RECT { left: r.left + 4, right: r.right - 4, ..r }, font, Color { r: 100, g: 100, b: 110, a: 255 });
                }
            }
        }
        BoxKind::Svg { xml } => {
            let tw = r.right - r.left;
            let th = r.bottom - r.top;
            if tw > 0 && th > 0 && !xml.is_empty() {
                let rw = (tw as u32).clamp(1, MAX_D2D_DIM);
                let rh = (th as u32).clamp(1, MAX_D2D_DIM);
                let key = (hash_bytes(xml), rw, rh);
                if !fonts.svg_cache.contains_key(&key) {
                    if let Some(entry) = rasterize_svg(xml, rw, rh) {
                        if fonts.svg_cache.len() >= MAX_RASTER_CACHE {
                            fonts.svg_cache.clear();
                        }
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
        BoxKind::Video { node, poster, .. } => {
            draw_video_box(c, env, *node, poster.as_deref(), &r, rad, fonts);
        }
        BoxKind::Audio { node, .. } => {
            draw_audio_box(c, env, *node, &r, fonts);
        }
        BoxKind::Input { value, placeholder, password, focused, multiline } => {
            let border = if *focused { 0xff0b_57d0 } else { 0xff88_8892 };
            c.round(&r, 4, 0xffff_ffff);
            c.ring(&r, 4, if *focused { 2 } else { 1 }, border, border);
            let shown = if value.is_empty() {
                placeholder.as_str()
            } else if *password {
                &"•".repeat(value.chars().count())
            } else {
                value.as_str()
            };
            let fg = if value.is_empty() {
                Color { r: 130, g: 130, b: 140, a: 255 }
            } else {
                Color::BLACK
            };
            let font = fonts.get(&b.style.font_family, b.style.font_size, false, false, false, false, false);
            if *multiline {
                let inner = RECT { left: r.left + 8, top: r.top + 6, right: r.right - 8, bottom: r.bottom - 6 };
                draw_text_flags(c, shown, &inner, font, fg, DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);
            } else {
                let inner = RECT { left: r.left + 8, top: r.top + 2, right: r.right - 8, bottom: r.bottom - 2 };
                draw_text_raw(c, shown, &inner, font, fg);
            }
        }
        BoxKind::Button { label } => {
            let bg = if b.style.background.is_visible() { b.style.background.argb() } else { 0xffef_eff2 };
            c.round(&r, rad.max(4), bg);
            c.ring(&r, rad.max(4), 1, 0xff9a_9aa4, 0xff9a_9aa4);
            let font = fonts.get(&b.style.font_family, b.style.font_size, b.style.font_bold, false, false, false, false);
            draw_text_raw_center(c, label, &r, font, b.style.color);
        }
        BoxKind::Checkbox { checked } => {
            let sq = RECT { left: r.left + 2, top: r.top + 2, right: r.left + 16, bottom: r.top + 16 };
            c.round(&sq, 3, if *checked { 0xff0b_57d0 } else { 0xffff_ffff });
            c.ring(&sq, 3, 1, if *checked { 0xff0b_57d0 } else { 0xff77_7780 }, if *checked { 0xff0b_57d0 } else { 0xff77_7780 });
            if *checked {
                let font = fonts.get(&[], 11.0, true, false, false, false, false);
                draw_text_raw_center(c, "✓", &sq, font, Color::WHITE);
            }
        }
        BoxKind::Select { selected_label } => {
            c.round(&r, 4, 0xffff_ffff);
            c.ring(&r, 4, 1, 0xff88_8892, 0xff88_8892);
            let font = fonts.get(&b.style.font_family, b.style.font_size, false, false, false, false, false);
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
    if as_sc {
        let layers = collect_stacking_layers(b);
        for path in &layers.neg {
            paint_stacking_path(c, env, b, path, child_sx, child_sy, next_sticky, fonts);
        }
        for ch in &b.children {
            if is_promoted_child(ch) {
                continue;
            }
            paint_box(c, env, ch, child_sx, child_sy, next_sticky, false, fonts);
        }
        for path in &layers.zero {
            paint_stacking_path(c, env, b, path, child_sx, child_sy, next_sticky, fonts);
        }
        for path in &layers.pos {
            paint_stacking_path(c, env, b, path, child_sx, child_sy, next_sticky, fonts);
        }
    } else {
        for ch in &b.children {
            if is_promoted_child(ch) {
                continue;
            }
            paint_box(c, env, ch, child_sx, child_sy, next_sticky, false, fonts);
        }
    }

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

    if let Some(st) = clip_state {
        c.restore_state(st);
    }
}

fn draw_find_bar(c: &Canvas, fb: &FindOverlay<'_>, vw: i32, vh: i32, has_v: bool, fonts: &mut FontCache) {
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
    let font = fonts.get(&[], 13.0, false, false, false, false, false);
    let query_rc = RECT {
        left: bar.left + 10,
        top: bar.top,
        right: (bar.right - 64).max(bar.left + 10),
        bottom: bar.bottom,
    };
    draw_text_flags(
        c,
        fb.query,
        &query_rc,
        font,
        Color { r: 32, g: 33, b: 36, a: 255 },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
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

fn draw_quick_tip(c: &Canvas, tip: &QuickTip<'_>, vw: i32, vh: i32, fonts: &mut FontCache) {
    if tip.text.trim().is_empty() || vw < 60 || vh < 36 {
        return;
    }
    let font = fonts.get(&[], 12.5, false, false, false, false, false);
    let max_tw = 280.min((vw - 32).max(40));
    let mut buf: Vec<u16> = tip.text.encode_utf16().collect();
    let mut mrc = RECT { left: 0, top: 0, right: max_tw, bottom: 0 };
    unsafe {
        let old = SelectObject(c.dc, font.into());
        DrawTextW(c.dc, &mut buf, &mut mrc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(c.dc, old);
    }
    let bw = (mrc.right.max(24) + 20).min((vw - 12).max(44));
    let bh = (mrc.bottom.max(14) + 12).min((vh - 12).max(26));
    let x = tip.x.clamp(6, (vw - bw - 6).max(6));
    let y = tip.y.clamp(6, (vh - bh - 6).max(6));
    let box_rc = RECT { left: x, top: y, right: x + bw, bottom: y + bh };
    c.round(&box_rc, 6, 0xf020_2124);
    c.ring(&box_rc, 6, 1, 0xff44_474e, 0xff44_474e);
    let text_rc = RECT {
        left: box_rc.left + 10,
        top: box_rc.top + 6,
        right: box_rc.right - 10,
        bottom: box_rc.bottom - 6,
    };
    draw_text_flags(c, tip.text, &text_rc, font, Color::WHITE, DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);
}

fn draw_text_flags(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color, flags: DRAW_TEXT_FORMAT) {
    if col.a == 0 {
        return;
    }
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    if buf.is_empty() {
        return;
    }
    let mut rc = *r;
    unsafe {
        let old = SelectObject(c.dc, font.into());
        SetBkMode(c.dc, TRANSPARENT);
        SetTextColor(c.dc, crate::gfx::cr(col.rgb()));
        DrawTextW(c.dc, &mut buf, &mut rc, flags);
        SelectObject(c.dc, old);
    }
}

fn draw_text_raw(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color) {
    draw_text_flags(c, s, r, font, col, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
}

fn draw_text_raw_center(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color) {
    draw_text_flags(c, s, r, font, col, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
}
