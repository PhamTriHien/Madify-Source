use crate::gfx::{Canvas, Image};
use crate::web::css::{Color, TextDeco};
use crate::web::layout::{BoxKind, LayoutBox, TextMetrics};
use std::collections::HashMap;
use std::rc::Rc;
use windows::core::w;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, DrawTextW, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CALCRECT, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL, HFONT, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};

pub struct GdiMetrics;

impl TextMetrics for GdiMetrics {
    fn measure(&self, text: &str, font_px: f32, bold: bool, italic: bool, mono: bool) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, font_px * 1.2);
        }
        unsafe {
            let dc = CreateCompatibleDC(None);
            let font = make_font(font_px, bold, italic, mono, false, false);
            let old = SelectObject(dc, font.into());
            let mut buf: Vec<u16> = text.encode_utf16().collect();
            let mut r = RECT::default();
            DrawTextW(dc, &mut buf, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            (r.right.max(0) as f32, r.bottom.max(font_px as i32) as f32)
        }
    }
}

unsafe fn make_font(px: f32, bold: bool, italic: bool, mono: bool, underline: bool, strike: bool) -> HFONT {
    let face = if mono { w!("Consolas") } else { w!("Segoe UI") };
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
        face,
    )
}

pub struct FontCache {
    fonts: HashMap<(u16, bool, bool, bool, bool, bool), HFONT>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self { fonts: HashMap::new() }
    }
}

impl FontCache {
    pub fn get(&mut self, px: f32, bold: bool, italic: bool, mono: bool, underline: bool, strike: bool) -> HFONT {
        let key = (px.round().clamp(8.0, 96.0) as u16, bold, italic, mono, underline, strike);
        *self.fonts.entry(key).or_insert_with(|| unsafe {
            make_font(key.0 as f32, key.1, key.2, key.3, key.4, key.5)
        })
    }
}

impl Drop for FontCache {
    fn drop(&mut self) {
        unsafe {
            for (_, f) in self.fonts.drain() {
                let _ = DeleteObject(f.into());
            }
        }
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

    paint_box(c, root, images, viewport_h as f32, scroll_y, fonts);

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

fn paint_box(
    c: &Canvas,
    b: &LayoutBox,
    images: &HashMap<String, Rc<Image>>,
    vh: f32,
    scroll_y: f32,
    fonts: &mut FontCache,
) {
    let top = b.rect.y - scroll_y;
    let bottom = top + b.rect.h;
    if bottom < -40.0 || top > vh + 40.0 {
        return;
    }
    let r = RECT {
        left: b.rect.x.round() as i32,
        top: top.round() as i32,
        right: (b.rect.x + b.rect.w).round() as i32,
        bottom: bottom.round() as i32,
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
                    let font = fonts.get(12.0, false, false, false, false, false);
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
            let font = fonts.get(b.style.font_size, false, false, false, false, false);
            let inner = RECT { left: r.left + 8, top: r.top + 2, right: r.right - 8, bottom: r.bottom - 2 };
            draw_text_raw(c, shown, &inner, font, fg);
        }
        BoxKind::Button { label } => {
            let bg = if b.style.background.is_visible() { b.style.background.argb() } else { 0xffef_eff2 };
            c.round(&r, rad.max(4), bg);
            c.ring(&r, rad.max(4), 1, 0xff9a_9aa4, 0xff9a_9aa4);
            let font = fonts.get(b.style.font_size, b.style.font_bold, false, false, false, false);
            draw_text_raw_center(c, label, &r, font, b.style.color);
        }
        BoxKind::Checkbox { checked } => {
            let sq = RECT { left: r.left + 2, top: r.top + 2, right: r.left + 16, bottom: r.top + 16 };
            c.round(&sq, 3, if *checked { 0xff0b_57d0 } else { 0xffff_ffff });
            c.ring(&sq, 3, 1, if *checked { 0xff0b_57d0 } else { 0xff77_7780 }, if *checked { 0xff0b_57d0 } else { 0xff77_7780 });
            if *checked {
                let font = fonts.get(11.0, true, false, false, false, false);
                draw_text_raw_center(c, "✓", &sq, font, Color::WHITE);
            }
        }
    }

    for child in &b.children {
        paint_box(c, child, images, vh, scroll_y, fonts);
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
        DrawTextW(
            c.dc,
            &mut buf,
            &mut rc,
            windows::Win32::Graphics::Gdi::DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
}
