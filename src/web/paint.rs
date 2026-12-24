use crate::gfx::{Canvas, Image, Surface};
use crate::web::css::{Color, Position, TextDeco};
use crate::web::font::WebFontRegistry;
use crate::web::layout::{paint_child_order, sticky_delta, BoxKind, LayoutBox, Mat2D, RectF, TextMetrics};
use std::cell::RefCell;
use std::collections::HashMap;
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
}

impl Default for FontCache {
    fn default() -> Self {
        Self {
            webfonts: WebFontRegistry::default(),
            fonts: HashMap::new(),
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

#[allow(clippy::too_many_arguments)]
pub fn render_page(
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
    fonts: &mut FontCache,
) {
    let bg = if root.style.background.is_visible() {
        root.style.background.rgb()
    } else {
        0xffffff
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

    paint_box(c, root, images, vw as f32, vh as f32, scroll_x, scroll_y, false, 0.0, fonts);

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
    b: &LayoutBox,
    images: &HashMap<String, Rc<Image>>,
    vw: f32,
    vh: f32,
    scroll_x: f32,
    scroll_y: f32,
    in_fixed: bool,
    sticky_off: f32,
    fonts: &mut FontCache,
) {
    if b.style.opacity <= 0.001 {
        return;
    }
    let now_fixed = in_fixed || b.style.position == Position::Fixed;
    let eff_scroll_x = if now_fixed { 0.0 } else { scroll_x };
    let eff_scroll_y = if now_fixed { 0.0 } else { scroll_y };
    let next_sticky = sticky_off + sticky_delta(b, eff_scroll_y);
    let screen_rect = RectF {
        x: b.rect.x - eff_scroll_x,
        y: b.rect.y - eff_scroll_y + next_sticky,
        w: b.rect.w,
        h: b.rect.h,
    };

    let can_cull = !b.has_special_desc
        && b.style.transform.is_empty()
        && !now_fixed
        && b.style.position == Position::Static;
    let can_cull_x = can_cull && (b.children.is_empty() || b.style.clips_overflow());
    if can_cull && (screen_rect.y + screen_rect.h < -40.0 || screen_rect.y > vh + 40.0) {
        return;
    }
    if can_cull_x && (screen_rect.x + screen_rect.w < -40.0 || screen_rect.x > vw + 40.0) {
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
        let br = ((bounds.x + bounds.w).ceil() as i32).min(vw.ceil() as i32);
        let bb = ((bounds.y + bounds.h).ceil() as i32).min(vh.ceil() as i32);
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
                paint_box_contents(&tc, b, screen_rect, images, vw, vh, scroll_x, scroll_y, now_fixed, next_sticky, fonts);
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

    paint_box_contents(c, b, screen_rect, images, vw, vh, scroll_x, scroll_y, now_fixed, next_sticky, fonts);

    if let Some(st) = tf_state {
        c.restore_state(st);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_box_contents(
    c: &Canvas,
    b: &LayoutBox,
    sr: RectF,
    images: &HashMap<String, Rc<Image>>,
    vw: f32,
    vh: f32,
    scroll_x: f32,
    scroll_y: f32,
    now_fixed: bool,
    next_sticky: f32,
    fonts: &mut FontCache,
) {
    let r = RECT {
        left: sr.x.round() as i32,
        top: sr.y.round() as i32,
        right: (sr.x + sr.w).round() as i32,
        bottom: (sr.y + sr.h).round() as i32,
    };
    let rad = b.style.border_radius.round() as i32;

    if !matches!(b.kind, BoxKind::TextRun { .. } | BoxKind::Hr) && b.style.background.is_visible() {
        let argb = b.style.background.argb();
        if rad > 0 {
            c.round(&r, rad, argb);
        } else {
            c.shade(&r, argb);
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
            if let Some(img) = images.get(src) {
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

    let order = paint_child_order(&b.children);
    for idx in order {
        paint_box(c, &b.children[idx], images, vw, vh, scroll_x, scroll_y, now_fixed, next_sticky, fonts);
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
