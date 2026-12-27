//! Thread-safe (`Send + Sync`) intermediate display list decoupled from Win32/GDI/D2D handles.

use crate::gfx::PbgraImage;
use crate::web::css::FilterOp;
use std::fmt;
use std::sync::Arc;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct TextFontSpec {
    pub family: String,
    pub fallbacks: Vec<String>,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub mono: bool,
    pub underline: bool,
    pub line_through: bool,
}

#[allow(dead_code)]
#[derive(Clone)]
pub enum DisplayCmd {
    FillRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
    },
    FillRoundedRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        color: u32,
    },
    StrokeRoundedRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        thickness: f32,
        color: u32,
    },
    StrokeBorderSides {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        widths: [f32; 4],
        colors: [u32; 4],
        radii: [f32; 4],
    },
    PunchVideoHole {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    },
    LinearGradient {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        angle_deg: f32,
        stops: Vec<(f32, u32)>,
    },
    RadialGradient {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        stops: Vec<(f32, u32)>,
    },
    BoxShadow {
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
    },
    DrawImage {
        image: Arc<PbgraImage>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    },
    DrawPbgra {
        cache_key: Option<u64>,
        src_w: u32,
        src_h: u32,
        pixels: Arc<[u32]>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    DrawSvg {
        key: u64,
        xml: Arc<str>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    DrawText {
        text: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
        font_id: u32,
        align: TextAlign,
        wrap: bool,
        ellipsis: bool,
        vcenter: bool,
    },
    PushClipRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    PopClipRect,
    PushClipRoundRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    },
    PopClipRoundRect,
    PushTransform {
        mat: [f32; 6],
    },
    PopTransform,
    PushOpacity {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
    },
    PopOpacity,
    PushFilter {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        filters: Vec<FilterOp>,
    },
    PopFilter,
    SubList {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        scale_x: f32,
        scale_y: f32,
        list: Arc<DisplayList>,
    },
}

impl fmt::Debug for DisplayCmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FillRect { x, y, w, h, color } => f
                .debug_struct("FillRect")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("color", &format_args!("0x{color:08X}"))
                .finish(),
            Self::FillRoundedRect { x, y, w, h, radii, color } => f
                .debug_struct("FillRoundedRect")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .field("color", &format_args!("0x{color:08X}"))
                .finish(),
            Self::StrokeRoundedRect { x, y, w, h, radii, thickness, color } => f
                .debug_struct("StrokeRoundedRect")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .field("thickness", thickness)
                .field("color", &format_args!("0x{color:08X}"))
                .finish(),
            Self::StrokeBorderSides { x, y, w, h, widths, colors, radii } => f
                .debug_struct("StrokeBorderSides")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("widths", widths)
                .field(
                    "colors",
                    &format_args!(
                        "[0x{:08X}, 0x{:08X}, 0x{:08X}, 0x{:08X}]",
                        colors[0], colors[1], colors[2], colors[3]
                    ),
                )
                .field("radii", radii)
                .finish(),
            Self::PunchVideoHole { x, y, w, h, radii } => f
                .debug_struct("PunchVideoHole")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .finish(),
            Self::LinearGradient { x, y, w, h, radii, angle_deg, stops } => f
                .debug_struct("LinearGradient")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .field("angle_deg", angle_deg)
                .field("stops", stops)
                .finish(),
            Self::RadialGradient { x, y, w, h, radii, stops } => f
                .debug_struct("RadialGradient")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .field("stops", stops)
                .finish(),
            Self::BoxShadow {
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
            } => f
                .debug_struct("BoxShadow")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .field("offset_x", offset_x)
                .field("offset_y", offset_y)
                .field("blur", blur)
                .field("spread", spread)
                .field("color", &format_args!("0x{color:08X}"))
                .field("inset", inset)
                .finish(),
            Self::DrawImage { image, x, y, w, h, radii } => f
                .debug_struct("DrawImage")
                .field("image_id", &image.id)
                .field("image_w", &image.w)
                .field("image_h", &image.h)
                .field("pixels_bytes", &image.pixels.len())
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .finish(),
            Self::DrawPbgra { cache_key, src_w, src_h, pixels, x, y, w, h } => f
                .debug_struct("DrawPbgra")
                .field("cache_key", cache_key)
                .field("src_w", src_w)
                .field("src_h", src_h)
                .field("pixels_len", &pixels.len())
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .finish(),
            Self::DrawSvg { key, xml, x, y, w, h } => f
                .debug_struct("DrawSvg")
                .field("key", key)
                .field("xml_len", &xml.len())
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .finish(),
            Self::DrawText { text, x, y, w, h, color, font_id, align, wrap, ellipsis, vcenter } => f
                .debug_struct("DrawText")
                .field("text", text)
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("color", &format_args!("0x{color:08X}"))
                .field("font_id", font_id)
                .field("align", align)
                .field("wrap", wrap)
                .field("ellipsis", ellipsis)
                .field("vcenter", vcenter)
                .finish(),
            Self::PushClipRect { x, y, w, h } => f
                .debug_struct("PushClipRect")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .finish(),
            Self::PopClipRect => f.write_str("PopClipRect"),
            Self::PushClipRoundRect { x, y, w, h, radii } => f
                .debug_struct("PushClipRoundRect")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .finish(),
            Self::PopClipRoundRect => f.write_str("PopClipRoundRect"),
            Self::PushTransform { mat } => f.debug_struct("PushTransform").field("mat", mat).finish(),
            Self::PopTransform => f.write_str("PopTransform"),
            Self::PushOpacity { x, y, w, h, alpha } => f
                .debug_struct("PushOpacity")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("alpha", alpha)
                .finish(),
            Self::PopOpacity => f.write_str("PopOpacity"),
            Self::PushFilter { x, y, w, h, filters } => f
                .debug_struct("PushFilter")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("filters", filters)
                .finish(),
            Self::PopFilter => f.write_str("PopFilter"),
            Self::SubList { x, y, w, h, radii, scale_x, scale_y, list } => f
                .debug_struct("SubList")
                .field("x", x)
                .field("y", y)
                .field("w", w)
                .field("h", h)
                .field("radii", radii)
                .field("scale_x", scale_x)
                .field("scale_y", scale_y)
                .field("list", list)
                .finish(),
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DisplayList {
    pub width: i32,
    pub height: i32,
    pub clear_color: u32,
    pub font_specs: Vec<TextFontSpec>,
    pub cmds: Vec<DisplayCmd>,
}

#[allow(dead_code)]
impl DisplayList {
    pub fn empty(width: i32, height: i32, clear_color: u32) -> Self {
        Self {
            width: width.max(0),
            height: height.max(0),
            clear_color,
            font_specs: Vec::new(),
            cmds: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }

    pub fn intern_font_spec(&mut self, spec: &TextFontSpec) -> u32 {
        if let Some(idx) = self.font_specs.iter().position(|existing| existing == spec) {
            return idx as u32;
        }
        let id = self.font_specs.len() as u32;
        self.font_specs.push(spec.clone());
        id
    }

    #[inline]
    pub fn font_spec(&self, font_id: u32) -> Option<&TextFontSpec> {
        self.font_specs.get(font_id as usize)
    }
}

#[allow(dead_code)]
#[inline]
pub const fn argb_from_rgb(rgb: u32) -> u32 {
    0xFF00_0000 | (rgb & 0x00FF_FFFF)
}

#[inline]
fn is_valid_rect(x: f32, y: f32, w: f32, h: f32) -> bool {
    x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0
}

#[inline]
fn has_alpha(color: u32) -> bool {
    (color >> 24) != 0
}

#[inline]
fn clamp_non_neg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

#[inline]
fn sanitize_radii(radii: [f32; 4]) -> [f32; 4] {
    [
        clamp_non_neg(radii[0]),
        clamp_non_neg(radii[1]),
        clamp_non_neg(radii[2]),
        clamp_non_neg(radii[3]),
    ]
}

#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

#[inline]
fn clamp_alpha(alpha: f32) -> f32 {
    if alpha.is_nan() {
        1.0
    } else {
        alpha.clamp(0.0, 1.0)
    }
}

fn sanitize_stops(stops: Vec<(f32, u32)>) -> Option<Vec<(f32, u32)>> {
    if stops.len() < 2 {
        return None;
    }
    let clean: Vec<(f32, u32)> = stops
        .into_iter()
        .filter(|(pos, _)| pos.is_finite())
        .map(|(pos, color)| (pos.clamp(0.0, 1.0), color))
        .collect();
    if clean.len() < 2 {
        None
    } else {
        Some(clean)
    }
}

fn sanitize_filter_op(op: FilterOp) -> FilterOp {
    match op {
        FilterOp::Blur(r) => FilterOp::Blur(clamp_non_neg(r)),
        FilterOp::Brightness(v) => {
            FilterOp::Brightness(if v.is_finite() { v.max(0.0) } else { 1.0 })
        }
        FilterOp::Contrast(v) => FilterOp::Contrast(if v.is_finite() { v.max(0.0) } else { 1.0 }),
        FilterOp::Grayscale(v) => {
            FilterOp::Grayscale(if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
        }
        FilterOp::Invert(v) => {
            FilterOp::Invert(if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
        }
        FilterOp::Opacity(v) => FilterOp::Opacity(clamp_alpha(v)),
        FilterOp::Saturate(v) => FilterOp::Saturate(if v.is_finite() { v.max(0.0) } else { 1.0 }),
        FilterOp::Sepia(v) => FilterOp::Sepia(if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }),
        FilterOp::HueRotate(deg) => FilterOp::HueRotate(finite_or_zero(deg)),
        FilterOp::DropShadow {
            dx,
            dy,
            blur,
            color,
        } => FilterOp::DropShadow {
            dx: finite_or_zero(dx),
            dy: finite_or_zero(dy),
            blur: clamp_non_neg(blur),
            color,
        },
    }
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct DisplayRecorder {
    list: DisplayList,
}

#[allow(dead_code)]
impl DisplayRecorder {
    pub fn new(width: i32, height: i32, clear_color: u32) -> Self {
        Self {
            list: DisplayList::empty(width, height, clear_color),
        }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if !is_valid_rect(x, y, w, h) || !has_alpha(color) {
            return;
        }
        self.list.cmds.push(DisplayCmd::FillRect { x, y, w, h, color });
    }

    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        color: u32,
    ) {
        if !is_valid_rect(x, y, w, h) || !has_alpha(color) {
            return;
        }
        self.list.cmds.push(DisplayCmd::FillRoundedRect {
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
            color,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        thickness: f32,
        color: u32,
    ) {
        if !is_valid_rect(x, y, w, h)
            || !has_alpha(color)
            || !thickness.is_finite()
            || thickness <= 0.0
        {
            return;
        }
        self.list.cmds.push(DisplayCmd::StrokeRoundedRect {
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
            thickness,
            color,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_border_sides(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        widths: [f32; 4],
        colors: [u32; 4],
        radii: [f32; 4],
    ) {
        if !is_valid_rect(x, y, w, h) {
            return;
        }
        let widths = [
            clamp_non_neg(widths[0]),
            clamp_non_neg(widths[1]),
            clamp_non_neg(widths[2]),
            clamp_non_neg(widths[3]),
        ];
        let any_visible = (0..4).any(|i| widths[i] > 0.0 && has_alpha(colors[i]));
        if !any_visible {
            return;
        }
        self.list.cmds.push(DisplayCmd::StrokeBorderSides {
            x,
            y,
            w,
            h,
            widths,
            colors,
            radii: sanitize_radii(radii),
        });
    }

    pub fn punch_video_hole(&mut self, x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) {
        if !is_valid_rect(x, y, w, h) {
            return;
        }
        self.list.cmds.push(DisplayCmd::PunchVideoHole {
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn linear_gradient(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        angle_deg: f32,
        stops: Vec<(f32, u32)>,
    ) {
        if !is_valid_rect(x, y, w, h) || !angle_deg.is_finite() {
            return;
        }
        let Some(stops) = sanitize_stops(stops) else {
            return;
        };
        self.list.cmds.push(DisplayCmd::LinearGradient {
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
            angle_deg,
            stops,
        });
    }

    pub fn radial_gradient(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        stops: Vec<(f32, u32)>,
    ) {
        if !is_valid_rect(x, y, w, h) {
            return;
        }
        let Some(stops) = sanitize_stops(stops) else {
            return;
        };
        self.list.cmds.push(DisplayCmd::RadialGradient {
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
            stops,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn box_shadow(
        &mut self,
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
        if !is_valid_rect(x, y, w, h)
            || !has_alpha(color)
            || !offset_x.is_finite()
            || !offset_y.is_finite()
            || !blur.is_finite()
            || !spread.is_finite()
        {
            return;
        }
        self.list.cmds.push(DisplayCmd::BoxShadow {
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
            offset_x,
            offset_y,
            blur: clamp_non_neg(blur),
            spread,
            color,
            inset,
        });
    }

    pub fn draw_image(
        &mut self,
        image: Arc<PbgraImage>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    ) {
        if !is_valid_rect(x, y, w, h) || image.w == 0 || image.h == 0 || image.pixels.is_empty() {
            return;
        }
        self.list.cmds.push(DisplayCmd::DrawImage {
            image,
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_pbgra(
        &mut self,
        cache_key: Option<u64>,
        src_w: u32,
        src_h: u32,
        pixels: Arc<[u32]>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) {
        if !is_valid_rect(x, y, w, h) || src_w == 0 || src_h == 0 {
            return;
        }
        let needed = (src_w as usize).checked_mul(src_h as usize);
        if needed.map_or(true, |n| pixels.len() < n) {
            return;
        }
        self.list.cmds.push(DisplayCmd::DrawPbgra {
            cache_key,
            src_w,
            src_h,
            pixels,
            x,
            y,
            w,
            h,
        });
    }

    pub fn draw_svg(&mut self, key: u64, xml: Arc<str>, x: f32, y: f32, w: f32, h: f32) {
        if !is_valid_rect(x, y, w, h) || xml.is_empty() {
            return;
        }
        self.list.cmds.push(DisplayCmd::DrawSvg { key, xml, x, y, w, h });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        text: impl Into<String>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
        mut font: TextFontSpec,
        align: TextAlign,
        wrap: bool,
        ellipsis: bool,
        vcenter: bool,
    ) {
        let text = text.into();
        if text.is_empty()
            || !has_alpha(color)
            || !font.size.is_finite()
            || font.size <= 0.0
            || !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
        {
            return;
        }
        font.weight = font.weight.clamp(100, 900);
        let font_id = self.list.intern_font_spec(&font);
        self.list.cmds.push(DisplayCmd::DrawText {
            text,
            x,
            y,
            w: clamp_non_neg(w),
            h: clamp_non_neg(h),
            color,
            font_id,
            align,
            wrap,
            ellipsis,
            vcenter,
        });
    }

    pub fn push_clip_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.list.cmds.push(DisplayCmd::PushClipRect {
            x: finite_or_zero(x),
            y: finite_or_zero(y),
            w: clamp_non_neg(w),
            h: clamp_non_neg(h),
        });
    }

    pub fn pop_clip_rect(&mut self) {
        self.list.cmds.push(DisplayCmd::PopClipRect);
    }

    pub fn push_clip_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) {
        self.list.cmds.push(DisplayCmd::PushClipRoundRect {
            x: finite_or_zero(x),
            y: finite_or_zero(y),
            w: clamp_non_neg(w),
            h: clamp_non_neg(h),
            radii: sanitize_radii(radii),
        });
    }

    pub fn pop_clip_round_rect(&mut self) {
        self.list.cmds.push(DisplayCmd::PopClipRoundRect);
    }

    pub fn push_transform(&mut self, mat: [f32; 6]) {
        let mat = if mat.iter().all(|v| v.is_finite()) {
            mat
        } else {
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        };
        self.list.cmds.push(DisplayCmd::PushTransform { mat });
    }

    pub fn pop_transform(&mut self) {
        self.list.cmds.push(DisplayCmd::PopTransform);
    }

    pub fn push_opacity(&mut self, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
        self.list.cmds.push(DisplayCmd::PushOpacity {
            x: finite_or_zero(x),
            y: finite_or_zero(y),
            w: clamp_non_neg(w),
            h: clamp_non_neg(h),
            alpha: clamp_alpha(alpha),
        });
    }

    pub fn pop_opacity(&mut self) {
        self.list.cmds.push(DisplayCmd::PopOpacity);
    }

    pub fn push_filter(&mut self, x: f32, y: f32, w: f32, h: f32, filters: Vec<FilterOp>) {
        let clean = filters.into_iter().map(sanitize_filter_op).collect();
        self.list.cmds.push(DisplayCmd::PushFilter {
            x: finite_or_zero(x),
            y: finite_or_zero(y),
            w: clamp_non_neg(w),
            h: clamp_non_neg(h),
            filters: clean,
        });
    }

    pub fn pop_filter(&mut self) {
        self.list.cmds.push(DisplayCmd::PopFilter);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sub_list(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        scale_x: f32,
        scale_y: f32,
        list: Arc<DisplayList>,
    ) {
        if !is_valid_rect(x, y, w, h) || !scale_x.is_finite() || !scale_y.is_finite() {
            return;
        }
        self.list.cmds.push(DisplayCmd::SubList {
            x,
            y,
            w,
            h,
            radii: sanitize_radii(radii),
            scale_x,
            scale_y,
            list,
        });
    }

    pub fn cmds_len(&self) -> usize {
        self.list.cmds.len()
    }

    pub fn finish(self) -> DisplayList {
        self.list
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DisplayList>();
    assert_send_sync::<DisplayCmd>();
};

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_font(size: f32, weight: u16) -> TextFontSpec {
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

    fn sample_image(id: u64, w: u32, h: u32) -> Arc<PbgraImage> {
        Arc::new(PbgraImage {
            id,
            w,
            h,
            pixels: vec![0xFF; (w * h * 4) as usize],
        })
    }

    #[test]
    fn empty_display_list_and_argb_helper() {
        let dl = DisplayList::empty(800, 600, argb_from_rgb(0x11_2233));
        assert_eq!(dl.width, 800);
        assert_eq!(dl.height, 600);
        assert_eq!(dl.clear_color, 0xFF11_2233);
        assert!(dl.font_specs.is_empty());
        assert!(dl.is_empty());

        let clamped = DisplayList::empty(-50, -1, argb_from_rgb(0xAB12_3456));
        assert_eq!(clamped.width, 0);
        assert_eq!(clamped.height, 0);
        assert_eq!(clamped.clear_color, 0xFF12_3456);
    }

    #[test]
    fn filters_invalid_rects_and_transparent_shapes() {
        let mut rec = DisplayRecorder::new(400, 300, 0xFFFF_FFFF);

        rec.fill_rect(0.0, 0.0, 0.0, 10.0, 0xFFFF_0000);
        rec.fill_rect(0.0, 0.0, 10.0, -2.0, 0xFFFF_0000);
        rec.fill_rect(f32::NAN, 0.0, 10.0, 10.0, 0xFFFF_0000);
        rec.fill_rect(0.0, 0.0, f32::INFINITY, 10.0, 0xFFFF_0000);
        rec.fill_rect(0.0, 0.0, 10.0, 10.0, 0x00FF_0000);

        rec.fill_rounded_rect(0.0, 0.0, 0.0, 10.0, [4.0; 4], 0xFFFF_0000);
        rec.fill_rounded_rect(0.0, 0.0, 10.0, 10.0, [4.0; 4], 0x0012_3456);

        rec.stroke_rounded_rect(0.0, 0.0, 10.0, 10.0, [4.0; 4], 0.0, 0xFFFF_0000);
        rec.stroke_rounded_rect(0.0, 0.0, 10.0, 10.0, [4.0; 4], -1.0, 0xFFFF_0000);
        rec.stroke_rounded_rect(0.0, 0.0, 10.0, 10.0, [4.0; 4], 2.0, 0x00FF_0000);
        rec.stroke_rounded_rect(0.0, 0.0, 10.0, 0.0, [4.0; 4], 2.0, 0xFFFF_0000);

        rec.stroke_border_sides(0.0, 0.0, 10.0, 10.0, [0.0; 4], [0xFFFF_0000; 4], [4.0; 4]);
        rec.stroke_border_sides(0.0, 0.0, 10.0, 10.0, [2.0; 4], [0x00FF_0000; 4], [4.0; 4]);
        rec.punch_video_hole(0.0, 0.0, 0.0, 10.0, [4.0; 4]);

        assert_eq!(rec.cmds_len(), 0);

        rec.fill_rect(1.0, 2.0, 20.0, 10.0, 0x80FF_0000);
        rec.fill_rounded_rect(1.0, 2.0, 20.0, 10.0, [-8.0, 4.0, f32::NAN, 2.0], 0xFFFF_0000);
        rec.stroke_rounded_rect(1.0, 2.0, 20.0, 10.0, [f32::NAN; 4], 1.5, 0xFFFF_0000);
        rec.stroke_border_sides(
            1.0,
            2.0,
            20.0,
            10.0,
            [-1.0, 2.0, 0.0, 3.0],
            [0xFFFF_0000, 0xFF00_FF00, 0x0, 0xFF00_00FF],
            [10.0, 0.0, 0.0, 10.0],
        );
        rec.punch_video_hole(5.0, 6.0, 100.0, 60.0, [8.0, 8.0, 0.0, 0.0]);

        let dl = rec.finish();
        assert!(!dl.is_empty());
        assert_eq!(dl.cmds.len(), 5);
        assert!(matches!(
            dl.cmds[1],
            DisplayCmd::FillRoundedRect { radii, .. } if radii == [0.0, 4.0, 0.0, 2.0]
        ));
        assert!(matches!(
            dl.cmds[2],
            DisplayCmd::StrokeRoundedRect { radii, thickness, .. }
                if radii == [0.0; 4] && thickness == 1.5
        ));
        assert!(matches!(
            dl.cmds[3],
            DisplayCmd::StrokeBorderSides { widths, radii, .. }
                if widths == [0.0, 2.0, 0.0, 3.0] && radii == [10.0, 0.0, 0.0, 10.0]
        ));
        assert!(matches!(
            dl.cmds[4],
            DisplayCmd::PunchVideoHole { radii, .. } if radii == [8.0, 8.0, 0.0, 0.0]
        ));
    }

    #[test]
    fn filters_text_clamps_font_weight_and_interns_specs() {
        let mut rec = DisplayRecorder::new(400, 300, 0xFFFF_FFFF);

        rec.draw_text(
            "",
            0.0,
            0.0,
            100.0,
            20.0,
            0xFF00_0000,
            sample_font(14.0, 400),
            TextAlign::Left,
            false,
            false,
            false,
        );
        rec.draw_text(
            "transparent",
            0.0,
            0.0,
            100.0,
            20.0,
            0x0000_0000,
            sample_font(14.0, 400),
            TextAlign::Left,
            false,
            false,
            false,
        );
        rec.draw_text(
            "zero size",
            0.0,
            0.0,
            100.0,
            20.0,
            0xFF00_0000,
            sample_font(0.0, 400),
            TextAlign::Left,
            false,
            false,
            false,
        );
        rec.draw_text(
            "nan size",
            0.0,
            0.0,
            100.0,
            20.0,
            0xFF00_0000,
            sample_font(f32::NAN, 400),
            TextAlign::Left,
            false,
            false,
            false,
        );
        assert_eq!(rec.cmds_len(), 0);

        rec.draw_text(
            "thin",
            5.0,
            10.0,
            120.0,
            24.0,
            0xFF22_2222,
            sample_font(16.0, 10),
            TextAlign::Center,
            true,
            false,
            true,
        );
        rec.draw_text(
            "thin-dup",
            5.0,
            20.0,
            120.0,
            24.0,
            0xFF22_2222,
            sample_font(16.0, 100),
            TextAlign::Center,
            true,
            false,
            true,
        );
        rec.draw_text(
            String::from("heavy"),
            5.0,
            40.0,
            120.0,
            24.0,
            0xFF22_2222,
            sample_font(16.0, 1200),
            TextAlign::Right,
            false,
            true,
            false,
        );

        let dl = rec.finish();
        assert_eq!(dl.cmds.len(), 3);
        assert_eq!(dl.font_specs.len(), 2);
        match &dl.cmds[0] {
            DisplayCmd::DrawText { text, font_id, align, .. } => {
                assert_eq!(text, "thin");
                assert_eq!(*font_id, 0);
                assert_eq!(dl.font_spec(*font_id).unwrap().weight, 100);
                assert_eq!(*align, TextAlign::Center);
            }
            other => panic!("unexpected cmd: {other:?}"),
        }
        match &dl.cmds[1] {
            DisplayCmd::DrawText { text, font_id, .. } => {
                assert_eq!(text, "thin-dup");
                assert_eq!(*font_id, 0);
            }
            other => panic!("unexpected cmd: {other:?}"),
        }
        match &dl.cmds[2] {
            DisplayCmd::DrawText { text, font_id, align, .. } => {
                assert_eq!(text, "heavy");
                assert_eq!(*font_id, 1);
                assert_eq!(dl.font_spec(*font_id).unwrap().weight, 900);
                assert_eq!(*align, TextAlign::Right);
            }
            other => panic!("unexpected cmd: {other:?}"),
        }
    }

    #[test]
    fn filters_gradients_shadows_and_media_commands() {
        let mut rec = DisplayRecorder::new(400, 300, 0xFFFF_FFFF);

        rec.linear_gradient(0.0, 0.0, 100.0, 50.0, [4.0; 4], 90.0, vec![(0.0, 0xFFFF_0000)]);
        rec.linear_gradient(
            0.0,
            0.0,
            0.0,
            50.0,
            [4.0; 4],
            90.0,
            vec![(0.0, 0xFFFF_0000), (1.0, 0xFF00_00FF)],
        );
        rec.linear_gradient(
            0.0,
            0.0,
            100.0,
            50.0,
            [4.0; 4],
            f32::NAN,
            vec![(0.0, 0xFFFF_0000), (1.0, 0xFF00_00FF)],
        );
        rec.radial_gradient(
            0.0,
            0.0,
            100.0,
            50.0,
            [4.0; 4],
            vec![(f32::NAN, 0xFFFF_0000), (1.0, 0xFF00_00FF)],
        );

        rec.box_shadow(0.0, 0.0, 0.0, 20.0, [4.0; 4], 0.0, 2.0, 6.0, 0.0, 0x8000_0000, false);
        rec.box_shadow(0.0, 0.0, 20.0, 20.0, [4.0; 4], 0.0, 2.0, 6.0, 0.0, 0x0000_0000, false);

        let zero_img = Arc::new(PbgraImage { id: 1, w: 0, h: 4, pixels: Vec::new() });
        rec.draw_image(zero_img, 0.0, 0.0, 10.0, 10.0, [2.0; 4]);
        let valid_img = sample_image(2, 2, 2);
        rec.draw_image(Arc::clone(&valid_img), 0.0, 0.0, 0.0, 10.0, [2.0; 4]);

        let short_pbgra: Arc<[u32]> = Arc::from(vec![0xFFFF_0000u32; 2]);
        rec.draw_pbgra(Some(10), 2, 2, short_pbgra, 0.0, 0.0, 10.0, 10.0);
        let good_pbgra: Arc<[u32]> = Arc::from(vec![0xFFFF_0000u32; 4]);
        rec.draw_pbgra(Some(11), 2, 2, Arc::clone(&good_pbgra), 0.0, 0.0, -5.0, 10.0);

        rec.draw_svg(1, Arc::from(""), 0.0, 0.0, 24.0, 24.0);
        rec.draw_svg(2, Arc::from("<svg/>"), 0.0, 0.0, 0.0, 24.0);

        assert_eq!(rec.cmds_len(), 0);

        rec.linear_gradient(
            0.0,
            0.0,
            100.0,
            50.0,
            [-3.0; 4],
            45.0,
            vec![(-0.5, 0xFFFF_0000), (1.5, 0xFF00_00FF)],
        );
        rec.radial_gradient(
            0.0,
            0.0,
            100.0,
            50.0,
            [6.0; 4],
            vec![(0.0, 0xFFFF_FFFF), (1.0, 0xFF00_0000)],
        );
        rec.box_shadow(10.0, 10.0, 80.0, 40.0, [-2.0; 4], 0.0, 4.0, -5.0, -2.0, 0x4000_0000, true);
        rec.draw_image(valid_img, 0.0, 0.0, 32.0, 32.0, [-1.0; 4]);
        rec.draw_pbgra(Some(42), 2, 2, good_pbgra, 4.0, 4.0, 16.0, 16.0);
        rec.draw_svg(99, Arc::from("<svg viewBox='0 0 10 10'/>"), 8.0, 8.0, 24.0, 24.0);

        let dl = rec.finish();
        assert_eq!(dl.cmds.len(), 6);
        match &dl.cmds[0] {
            DisplayCmd::LinearGradient { radii, stops, .. } => {
                assert_eq!(*radii, [0.0; 4]);
                assert_eq!(stops, &vec![(0.0, 0xFFFF_0000), (1.0, 0xFF00_00FF)]);
            }
            other => panic!("unexpected cmd: {other:?}"),
        }
        match &dl.cmds[2] {
            DisplayCmd::BoxShadow { radii, blur, spread, inset, .. } => {
                assert_eq!(*radii, [0.0; 4]);
                assert_eq!(*blur, 0.0);
                assert_eq!(*spread, -2.0);
                assert!(*inset);
            }
            other => panic!("unexpected cmd: {other:?}"),
        }
        assert!(matches!(dl.cmds[3], DisplayCmd::DrawImage { radii, .. } if radii == [0.0; 4]));
        assert!(matches!(dl.cmds[4], DisplayCmd::DrawPbgra { cache_key: Some(42), .. }));
        assert!(matches!(dl.cmds[5], DisplayCmd::DrawSvg { key: 99, .. }));
    }

    #[test]
    fn records_balanced_push_pop_and_clamps_values() {
        let mut rec = DisplayRecorder::new(640, 480, 0xFFFF_FFFF);

        rec.push_clip_rect(-10.0, 0.0, 200.0, 100.0);
        rec.push_clip_round_rect(10.0, 10.0, 100.0, 50.0, [-4.0; 4]);
        rec.push_transform([2.0, 0.0, 0.0, 2.0, 5.0, 6.0]);
        rec.push_opacity(0.0, 0.0, 100.0, 50.0, 1.75);
        rec.fill_rect(0.0, 0.0, 50.0, 25.0, 0xFF33_6699);
        rec.pop_opacity();
        rec.pop_transform();
        rec.pop_clip_round_rect();
        rec.pop_clip_rect();

        rec.push_transform([f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]);
        rec.push_opacity(0.0, 0.0, 10.0, 10.0, -0.5);
        rec.pop_opacity();
        rec.pop_transform();

        let dl = rec.finish();
        assert_eq!(dl.cmds.len(), 13);

        let mut clip_depth = 0i32;
        let mut rclip_depth = 0i32;
        let mut xform_depth = 0i32;
        let mut opacity_depth = 0i32;
        for cmd in &dl.cmds {
            match cmd {
                DisplayCmd::PushClipRect { .. } => clip_depth += 1,
                DisplayCmd::PopClipRect => clip_depth -= 1,
                DisplayCmd::PushClipRoundRect { radii, .. } => {
                    assert_eq!(*radii, [0.0; 4]);
                    rclip_depth += 1;
                }
                DisplayCmd::PopClipRoundRect => rclip_depth -= 1,
                DisplayCmd::PushTransform { .. } => xform_depth += 1,
                DisplayCmd::PopTransform => xform_depth -= 1,
                DisplayCmd::PushOpacity { alpha, .. } => {
                    assert!((0.0..=1.0).contains(alpha));
                    opacity_depth += 1;
                }
                DisplayCmd::PopOpacity => opacity_depth -= 1,
                _ => {}
            }
            assert!(clip_depth >= 0 && rclip_depth >= 0 && xform_depth >= 0 && opacity_depth >= 0);
        }
        assert_eq!((clip_depth, rclip_depth, xform_depth, opacity_depth), (0, 0, 0, 0));

        assert!(matches!(
            dl.cmds[3],
            DisplayCmd::PushOpacity { alpha, .. } if alpha == 1.0
        ));
        assert!(matches!(
            dl.cmds[9],
            DisplayCmd::PushTransform { mat } if mat == [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        ));
        assert!(matches!(
            dl.cmds[10],
            DisplayCmd::PushOpacity { alpha, .. } if alpha == 0.0
        ));
    }

    #[test]
    fn supports_nested_sublist_and_send_sync_transfer() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TextAlign>();
        assert_send_sync::<TextFontSpec>();
        assert_send_sync::<DisplayCmd>();
        assert_send_sync::<DisplayList>();
        assert_send_sync::<DisplayRecorder>();

        let mut child_rec = DisplayRecorder::new(100, 100, 0x0000_0000);
        child_rec.fill_rect(0.0, 0.0, 100.0, 100.0, 0xFF11_2233);
        let child = Arc::new(child_rec.finish());

        let mut root_rec = DisplayRecorder::new(800, 600, 0xFFFF_FFFF);
        root_rec.sub_list(10.0, 20.0, 0.0, 100.0, [4.0; 4], 1.0, 1.0, Arc::clone(&child));
        root_rec.sub_list(10.0, 20.0, 100.0, 100.0, [4.0; 4], f32::NAN, 1.0, Arc::clone(&child));
        assert_eq!(root_rec.cmds_len(), 0);

        root_rec.sub_list(10.0, 20.0, 100.0, 100.0, [-5.0; 4], 1.5, 1.5, Arc::clone(&child));
        let root = Arc::new(root_rec.finish());

        let moved = Arc::clone(&root);
        let debug_str = std::thread::spawn(move || {
            assert_eq!(moved.cmds.len(), 1);
            match &moved.cmds[0] {
                DisplayCmd::SubList { radii, scale_x, scale_y, list, .. } => {
                    assert_eq!(*radii, [0.0; 4]);
                    assert_eq!((*scale_x, *scale_y), (1.5, 1.5));
                    assert_eq!(list.cmds.len(), 1);
                }
                other => panic!("unexpected cmd: {other:?}"),
            }
            format!("{moved:?}")
        })
        .join()
        .expect("worker thread panicked");

        assert!(debug_str.contains("SubList"));
    }

    #[test]
    fn phase9_records_balanced_push_pop_filter_and_sanitizes_ops() {
        use crate::web::css::Color;

        let mut rec = DisplayRecorder::new(400, 300, 0xFFFF_FFFF);
        rec.push_filter(
            f32::NAN,
            10.0,
            -5.0,
            120.0,
            vec![
                FilterOp::Blur(-3.0),
                FilterOp::Brightness(f32::NAN),
                FilterOp::Grayscale(2.5),
                FilterOp::Opacity(f32::NAN),
                FilterOp::DropShadow {
                    dx: f32::INFINITY,
                    dy: 4.0,
                    blur: -2.0,
                    color: Color::BLACK,
                },
            ],
        );
        rec.fill_rect(10.0, 10.0, 80.0, 40.0, 0xFF33_6699);
        rec.pop_filter();

        let dl = rec.finish();
        assert_eq!(dl.cmds.len(), 3);
        match &dl.cmds[0] {
            DisplayCmd::PushFilter { x, y, w, h, filters } => {
                assert_eq!((*x, *y, *w, *h), (0.0, 10.0, 0.0, 120.0));
                assert_eq!(filters.len(), 5);
                assert_eq!(filters[0], FilterOp::Blur(0.0));
                assert_eq!(filters[1], FilterOp::Brightness(1.0));
                assert_eq!(filters[2], FilterOp::Grayscale(1.0));
                assert_eq!(filters[3], FilterOp::Opacity(1.0));
                assert_eq!(
                    filters[4],
                    FilterOp::DropShadow {
                        dx: 0.0,
                        dy: 4.0,
                        blur: 0.0,
                        color: Color::BLACK,
                    }
                );
            }
            other => panic!("expected PushFilter, got {other:?}"),
        }
        assert!(matches!(dl.cmds[2], DisplayCmd::PopFilter));
        let dbg = format!("{:?}", dl.cmds[0]);
        assert!(dbg.contains("PushFilter"));
        assert_eq!(format!("{:?}", dl.cmds[2]), "PopFilter");
    }
}
