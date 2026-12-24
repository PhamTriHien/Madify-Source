use crate::gfx::{Canvas, Image, Surface};
use crate::web::css::{Color, Position, TextDeco};
use crate::web::font::WebFontRegistry;
use crate::web::layout::{paint_child_order, sticky_delta, BoxKind, LayoutBox, Mat2D, RectF, TextMetrics};
use std::collections::HashMap;
use std::rc::Rc;
use windows::core::HSTRING;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, DrawTextW, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CALCRECT, DT_CENTER,
    DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL, HDC, HFONT,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};

pub struct GdiMetrics<'a> {
    dc: HDC,
    webfonts: &'a WebFontRegistry,
}

impl<'a> GdiMetrics<'a> {
    pub fn new(webfonts: &'a WebFontRegistry) -> Self {
        Self {
            dc: unsafe { CreateCompatibleDC(None) },
            webfonts,
        }
    }
}

impl Drop for GdiMetrics<'_> {
    fn drop(&mut self) {
        unsafe {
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
        unsafe {
            let font = make_font(&face, font_px, bold, italic, false, false);
            let old = SelectObject(self.dc, font.into());
            let mut buf: Vec<u16> = text.encode_utf16().collect();
            let mut r = RECT::default();
            DrawTextW(self.dc, &mut buf, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(self.dc, old);
            let _ = DeleteObject(font.into());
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
        let low = fam.trim().to_ascii_lowercase();
        match low.as_str() {
            "monospace" | "ui-monospace" => return "Consolas".into(),
            "serif" | "ui-serif" => return "Georgia".into(),
            "sans-serif" | "system-ui" | "ui-sans-serif" => return "Segoe UI".into(),
            "" => {}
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

#[allow(clippy::too_many_arguments)]
pub fn render_page(
    c: &Canvas,
    root: &LayoutBox,
    images: &HashMap<String, Rc<Image>>,
    viewport_w: i32,
    viewport_h: i32,
    scroll_y: f32,
    total_h: f32,
    selection: Option<(f32, f32)>,
    fonts: &mut FontCache,
) {
    let bg = if root.style.background.is_visible() {
        root.style.background.rgb()
    } else {
        0xffffff
    };
    let full = RECT { left: 0, top: 0, right: viewport_w, bottom: viewport_h };
    c.fill(&full, bg);

    if let Some((y1, y2)) = selection {
        let (lo, hi) = ((y1.min(y2) - scroll_y) as i32, (y1.max(y2) - scroll_y) as i32);
        let sr = RECT {
            left: 0,
            top: lo.max(0),
            right: viewport_w,
            bottom: hi.min(viewport_h),
        };
        if sr.bottom > sr.top {
            c.shade(&sr, 0x3333_99ff);
        }
    }

    paint_box(c, root, images, viewport_w as f32, viewport_h as f32, scroll_y, false, 0.0, fonts);

    if total_h > viewport_h as f32 {
        let ratio = (viewport_h as f32 / total_h).clamp(0.06, 1.0);
        let thumb_h = (viewport_h as f32 * ratio) as i32;
        let max_scroll = (total_h - viewport_h as f32).max(1.0);
        let thumb_y = ((scroll_y / max_scroll) * (viewport_h - thumb_h) as f32) as i32;
        let sb = RECT {
            left: viewport_w - 8,
            top: thumb_y + 2,
            right: viewport_w - 2,
            bottom: (thumb_y + thumb_h - 2).min(viewport_h),
        };
        c.round(&sb, 3, 0x5588_8888);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_box(
    c: &Canvas,
    b: &LayoutBox,
    images: &HashMap<String, Rc<Image>>,
    vw: f32,
    vh: f32,
    scroll_y: f32,
    in_fixed: bool,
    sticky_off: f32,
    fonts: &mut FontCache,
) {
    if b.style.opacity <= 0.001 {
        return;
    }
    let now_fixed = in_fixed || b.style.position == Position::Fixed;
    let eff_scroll = if now_fixed { 0.0 } else { scroll_y };
    let next_sticky = sticky_off + sticky_delta(b, eff_scroll);
    let screen_rect = RectF {
        x: b.rect.x,
        y: b.rect.y - eff_scroll + next_sticky,
        w: b.rect.w,
        h: b.rect.h,
    };

    let can_cull = !b.has_special_desc
        && b.style.transform.is_empty()
        && !now_fixed
        && b.style.position == Position::Static;
    if can_cull && (screen_rect.y + screen_rect.h < -40.0 || screen_rect.y > vh + 40.0) {
        return;
    }

    if b.style.opacity < 0.999 && b.style.transform.is_empty() {
        let bx = (screen_rect.x.floor() as i32).max(0);
        let by = (screen_rect.y.floor() as i32).max(0);
        let br = ((screen_rect.x + screen_rect.w).ceil() as i32).min(vw.ceil() as i32);
        let bb = ((screen_rect.y + screen_rect.h).ceil() as i32).min(vh.ceil() as i32);
        let tw = br - bx;
        let th = bb - by;
        if tw > 0 && th > 0 {
            let tmp = Surface::new(c.dc, tw, th);
            c.copy_backdrop_to(&tmp, bx, by, tw, th);
            {
                let tc = Canvas::new(tmp.dc);
                tc.concat_transform(&Mat2D::translate(-bx as f32, -by as f32).0);
                paint_box_contents(&tc, b, screen_rect, images, vw, vh, scroll_y, now_fixed, next_sticky, fonts);
            }
            let alpha = (b.style.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
            c.alpha_blend_surface(&tmp, bx, by, tw, th, alpha);
        }
        return;
    }

    let tf_state = if !b.style.transform.is_empty() {
        let st = c.save_state();
        let mat = Mat2D::for_box(screen_rect, &b.style);
        c.concat_transform(&mat.0);
        Some(st)
    } else {
        None
    };

    paint_box_contents(c, b, screen_rect, images, vw, vh, scroll_y, now_fixed, next_sticky, fonts);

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
        BoxKind::Input { value, placeholder, password, focused } => {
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
            let inner = RECT { left: r.left + 8, top: r.top + 2, right: r.right - 8, bottom: r.bottom - 2 };
            draw_text_raw(c, shown, &inner, font, fg);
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
    }

    let clip_state = if b.style.clips_overflow() && !b.children.is_empty() {
        let st = c.save_state();
        c.clip_rect(r.left, r.top, r.right - r.left, r.bottom - r.top);
        Some(st)
    } else {
        None
    };

    let order = paint_child_order(&b.children);
    for idx in order {
        paint_box(c, &b.children[idx], images, vw, vh, scroll_y, now_fixed, next_sticky, fonts);
    }

    if let Some(st) = clip_state {
        c.restore_state(st);
    }
}

fn draw_text_raw(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color) {
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    if buf.is_empty() {
        return;
    }
    let mut rc = *r;
    unsafe {
        SelectObject(c.dc, font.into());
        SetBkMode(c.dc, TRANSPARENT);
        SetTextColor(c.dc, crate::gfx::cr(col.rgb()));
        DrawTextW(c.dc, &mut buf, &mut rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    }
}

fn draw_text_raw_center(c: &Canvas, s: &str, r: &RECT, font: HFONT, col: Color) {
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    if buf.is_empty() {
        return;
    }
    let mut rc = *r;
    unsafe {
        SelectObject(c.dc, font.into());
        SetBkMode(c.dc, TRANSPARENT);
        SetTextColor(c.dc, crate::gfx::cr(col.rgb()));
        DrawTextW(c.dc, &mut buf, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    }
}
