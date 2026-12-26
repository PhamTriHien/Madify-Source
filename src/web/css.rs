use crate::web::dom::{Document, NodeId, NodeKind};
use crate::web::url::ParsedUrl;
use std::borrow::Cow;
use std::collections::HashMap;

const MAX_CSS_DEPTH: usize = 64;
const MAX_GRID_TRACKS: usize = 512;
const MAX_CSS_VAR_LEN: usize = 16_384;
const MAX_CSS_VAR_EXPANSIONS: usize = 4_096;
const MAX_CSS_VAR_SCAN_BYTES: usize = 65_536;
const PAREN_MAP_LAZY_THRESHOLD: usize = 256;
const MAX_CALC_NODES: usize = 256;

fn strip_prefix_ascii_ci<'a>(s: &'a str, pfx: &str) -> Option<&'a str> {
    (s.len() >= pfx.len() && s.is_char_boundary(pfx.len()) && s[..pfx.len()].eq_ignore_ascii_case(pfx))
        .then(|| &s[pfx.len()..])
}

fn strip_suffix_ascii_ci<'a>(s: &'a str, sfx: &str) -> Option<&'a str> {
    let split = s.len().checked_sub(sfx.len())?;
    (s.is_char_boundary(split) && s[split..].eq_ignore_ascii_case(sfx))
        .then(|| &s[..split])
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    InlineBlock,
    Flex,
    Grid,
    Table,
    TableRow,
    TableCell,
    ListItem,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JustifyContent {
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignItems {
    Stretch,
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Pre,
    NoWrap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextDeco {
    None,
    Underline,
    LineThrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorKind {
    Default,
    Pointer,
    Text,
    NotAllowed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Visible,
    Hidden,
    Collapse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BgSize {
    Auto,
    Cover,
    Contain,
    Dims(SizeVal, SizeVal),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BgPos {
    Pct(f32),
    Px(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgRepeat {
    Repeat,
    NoRepeat,
    RepeatX,
    RepeatY,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeVal {
    Auto,
    Px(f32),
    Pct(f32),
}

impl SizeVal {
    #[cfg(test)]
    pub fn resolve(&self, basis: f32) -> Option<f32> {
        match *self {
            SizeVal::Auto => None,
            SizeVal::Px(px) => Some(px),
            SizeVal::Pct(p) => Some(basis * p / 100.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalcExpr {
    Px(f32),
    Pct(f32),
    Add(Box<CalcExpr>, Box<CalcExpr>),
    Sub(Box<CalcExpr>, Box<CalcExpr>),
    Mul(Box<CalcExpr>, f32),
    Div(Box<CalcExpr>, f32),
    Min(Vec<CalcExpr>),
    Max(Vec<CalcExpr>),
    Clamp(Box<CalcExpr>, Box<CalcExpr>, Box<CalcExpr>),
}

impl CalcExpr {
    pub fn eval(&self, basis: f32) -> f32 {
        let v = match self {
            CalcExpr::Px(px) => *px,
            CalcExpr::Pct(p) => basis * p / 100.0,
            CalcExpr::Add(a, b) => a.eval(basis) + b.eval(basis),
            CalcExpr::Sub(a, b) => a.eval(basis) - b.eval(basis),
            CalcExpr::Mul(a, k) => a.eval(basis) * k,
            CalcExpr::Div(a, k) => {
                if k.abs() < 1e-6 {
                    0.0
                } else {
                    a.eval(basis) / k
                }
            }
            CalcExpr::Min(items) => items
                .iter()
                .map(|e| e.eval(basis))
                .reduce(f32::min)
                .unwrap_or(0.0),
            CalcExpr::Max(items) => items
                .iter()
                .map(|e| e.eval(basis))
                .reduce(f32::max)
                .unwrap_or(0.0),
            CalcExpr::Clamp(lo, val, hi) => {
                let min_v = lo.eval(basis);
                let max_v = hi.eval(basis);
                val.eval(basis).min(max_v).max(min_v)
            }
        };
        Some(v).filter(|x| x.is_finite()).unwrap_or(0.0)
    }

    pub fn has_pct(&self) -> bool {
        match self {
            CalcExpr::Px(_) => false,
            CalcExpr::Pct(_) => true,
            CalcExpr::Add(a, b) | CalcExpr::Sub(a, b) => a.has_pct() || b.has_pct(),
            CalcExpr::Mul(a, _) | CalcExpr::Div(a, _) => a.has_pct(),
            CalcExpr::Min(items) | CalcExpr::Max(items) => items.iter().any(CalcExpr::has_pct),
            CalcExpr::Clamp(lo, val, hi) => lo.has_pct() || val.has_pct() || hi.has_pct(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GradientStop {
    pub color: Color,
    pub pos: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum BackgroundImage {
    #[default]
    None,
    LinearGradient {
        angle_deg: f32,
        stops: Vec<GradientStop>,
    },
    RadialGradient {
        stops: Vec<GradientStop>,
    },
    Url(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GridTrack {
    Px(f32),
    Pct(f32),
    Fr(f32),
    Auto,
    MinMax(Box<GridTrack>, Box<GridTrack>),
    AutoFill(Box<GridTrack>),
    AutoFit(Box<GridTrack>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridPlacement {
    pub start: Option<i32>,
    pub end: Option<i32>,
    pub span: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TransformOp {
    Translate(SizeVal, SizeVal),
    Scale(f32, f32),
    Rotate(f32),
    Skew(f32, f32),
    Matrix([f32; 6]),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self { r: 0, g: 0, b: 0, a: 0 };
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0, a: 255 };
    pub const WHITE: Self = Self { r: 255, g: 255, b: 255, a: 255 };

    pub fn argb(self) -> u32 {
        ((self.a as u32) << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }

    pub fn rgb(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }

    pub fn is_visible(self) -> bool {
        self.a > 0
    }

    pub fn to_hex(&self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

#[derive(Clone, Debug)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Color,
    pub background: Color,
    pub background_image: BackgroundImage,
    pub box_shadows: Vec<BoxShadow>,
    pub content: Option<String>,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_bold: bool,
    pub font_italic: bool,
    pub font_mono: bool,
    pub font_family: Vec<String>,
    pub line_height: f32,
    pub text_align: TextAlign,
    pub text_deco: TextDeco,
    pub white_space: WhiteSpace,
    pub margin: Edges,
    pub margin_auto_x: bool,
    pub margin_auto_left: bool,
    pub margin_auto_right: bool,
    pub vars: HashMap<String, String>,
    pub padding: Edges,
    pub border_width: Edges,
    pub border_color: Color,
    pub border_colors: [Color; 4],
    pub border_radius: f32,
    pub border_radius_pct: Option<f32>,
    pub visibility: Visibility,
    pub object_fit: ObjectFit,
    pub text_overflow_ellipsis: bool,
    pub aspect_ratio: Option<f32>,
    pub background_size: BgSize,
    pub background_repeat: BgRepeat,
    pub bg_pos_x: BgPos,
    pub bg_pos_y: BgPos,
    pub svg_fill: Option<String>,
    pub svg_stroke: Option<String>,
    pub width: SizeVal,
    pub max_width: SizeVal,
    pub min_width: SizeVal,
    pub height: SizeVal,
    pub max_height: SizeVal,
    pub min_height: SizeVal,
    pub width_calc: Option<CalcExpr>,
    pub max_width_calc: Option<CalcExpr>,
    pub min_width_calc: Option<CalcExpr>,
    pub height_calc: Option<CalcExpr>,
    pub max_height_calc: Option<CalcExpr>,
    pub min_height_calc: Option<CalcExpr>,
    pub box_sizing_border: bool,
    pub flex_dir: FlexDirection,
    pub flex_wrap: bool,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: SizeVal,
    pub flex_basis_calc: Option<CalcExpr>,
    pub order: i32,
    pub justify: JustifyContent,
    pub align: AlignItems,
    pub justify_items: AlignItems,
    pub justify_self: Option<AlignItems>,
    pub align_self: Option<AlignItems>,
    pub row_gap: f32,
    pub col_gap: f32,
    pub grid_template_cols: Vec<GridTrack>,
    pub grid_template_rows: Vec<GridTrack>,
    pub grid_auto_rows: Option<GridTrack>,
    pub grid_col: GridPlacement,
    pub grid_row: GridPlacement,
    pub position: Position,
    pub top: SizeVal,
    pub right: SizeVal,
    pub bottom: SizeVal,
    pub left: SizeVal,
    pub top_calc: Option<CalcExpr>,
    pub right_calc: Option<CalcExpr>,
    pub bottom_calc: Option<CalcExpr>,
    pub left_calc: Option<CalcExpr>,
    pub z_index: Option<i32>,
    pub float: Float,
    pub clear: Clear,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub cursor: CursorKind,
    pub opacity: f32,
    pub transform: Vec<TransformOp>,
    pub transform_origin: (SizeVal, SizeVal),
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            color: Color::BLACK,
            background: Color::TRANSPARENT,
            background_image: BackgroundImage::None,
            box_shadows: Vec::new(),
            content: None,
            font_size: 16.0,
            font_weight: 400,
            font_bold: false,
            font_italic: false,
            font_mono: false,
            font_family: Vec::new(),
            line_height: 1.4,
            text_align: TextAlign::Left,
            text_deco: TextDeco::None,
            white_space: WhiteSpace::Normal,
            margin: Edges::default(),
            margin_auto_x: false,
            margin_auto_left: false,
            margin_auto_right: false,
            vars: HashMap::new(),
            padding: Edges::default(),
            border_width: Edges::default(),
            border_color: Color { r: 200, g: 200, b: 200, a: 255 },
            border_colors: [Color::TRANSPARENT; 4],
            border_radius: 0.0,
            border_radius_pct: None,
            visibility: Visibility::Visible,
            object_fit: ObjectFit::Fill,
            text_overflow_ellipsis: false,
            aspect_ratio: None,
            background_size: BgSize::Auto,
            background_repeat: BgRepeat::Repeat,
            bg_pos_x: BgPos::Pct(0.0),
            bg_pos_y: BgPos::Pct(0.0),
            svg_fill: None,
            svg_stroke: None,
            width: SizeVal::Auto,
            max_width: SizeVal::Auto,
            min_width: SizeVal::Auto,
            height: SizeVal::Auto,
            max_height: SizeVal::Auto,
            min_height: SizeVal::Auto,
            width_calc: None,
            max_width_calc: None,
            min_width_calc: None,
            height_calc: None,
            max_height_calc: None,
            min_height_calc: None,
            box_sizing_border: false,
            flex_dir: FlexDirection::Row,
            flex_wrap: false,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: SizeVal::Auto,
            flex_basis_calc: None,
            order: 0,
            justify: JustifyContent::Start,
            align: AlignItems::Stretch,
            justify_items: AlignItems::Stretch,
            justify_self: None,
            align_self: None,
            row_gap: 0.0,
            col_gap: 0.0,
            grid_template_cols: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_auto_rows: None,
            grid_col: GridPlacement::default(),
            grid_row: GridPlacement::default(),
            position: Position::Static,
            top: SizeVal::Auto,
            right: SizeVal::Auto,
            bottom: SizeVal::Auto,
            left: SizeVal::Auto,
            top_calc: None,
            right_calc: None,
            bottom_calc: None,
            left_calc: None,
            z_index: None,
            float: Float::None,
            clear: Clear::None,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            cursor: CursorKind::Default,
            opacity: 1.0,
            transform: Vec::new(),
            transform_origin: (SizeVal::Pct(50.0), SizeVal::Pct(50.0)),
        }
    }
}

impl ComputedStyle {
    pub fn inherit_from(parent: &Self) -> Self {
        Self {
            color: parent.color,
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            font_bold: parent.font_bold,
            font_italic: parent.font_italic,
            font_mono: parent.font_mono,
            font_family: parent.font_family.clone(),
            line_height: parent.line_height,
            text_align: parent.text_align,
            text_deco: parent.text_deco,
            white_space: parent.white_space,
            visibility: parent.visibility,
            cursor: parent.cursor,
            svg_fill: parent.svg_fill.clone(),
            svg_stroke: parent.svg_stroke.clone(),
            vars: if parent.vars.is_empty() {
                HashMap::new()
            } else {
                parent
                    .vars
                    .iter()
                    .filter(|(_, v)| v.len() <= MAX_CSS_VAR_LEN)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            },
            ..Self::default()
        }
    }

    pub fn clips_overflow(&self) -> bool {
        self.overflow_x != Overflow::Visible || self.overflow_y != Overflow::Visible
    }

    pub fn is_stacking_context(&self) -> bool {
        (self.position != Position::Static && self.z_index.is_some())
            || self.opacity < 0.999
            || !self.transform.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct FontFaceRule {
    pub family: String,
    pub src_urls: Vec<(String, Option<String>)>,
    pub font_weight: u16,
    pub italic: bool,
    pub unicode_range: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub selectors: Vec<String>,
    pub decls: Vec<Decl>,
    pub layer: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Decl {
    pub prop: String,
    pub val: String,
    pub important: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CssSheet {
    pub base_url: Option<String>,
    pub rules: Vec<(Option<String>, Rule)>,
    pub font_faces: Vec<FontFaceRule>,
    pub layer_order: Vec<String>,
    pub imports: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct PseudoStyles {
    pub before: HashMap<NodeId, ComputedStyle>,
    pub after: HashMap<NodeId, ComputedStyle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PseudoKind {
    Before,
    After,
}

pub fn parse_css(input: &str) -> CssSheet {
    parse_css_with_base(input, None)
}

pub fn parse_css_with_base(input: &str, base_url: Option<String>) -> CssSheet {
    let cleaned = strip_comments(input);
    let parsed_base = base_url.as_deref().and_then(ParsedUrl::parse);
    let mut sheet = CssSheet {
        base_url,
        ..CssSheet::default()
    };
    let mut anon_layer = 0usize;
    parse_block(&cleaned, None, None, &mut anon_layer, parsed_base.as_ref(), &mut sheet, 0);
    sheet
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            if let Some(rel) = s[i + 2..].find("*/") {
                i += rel + 4;
                continue;
            }
            break;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn qualify_layer(parent: Option<&str>, name: &str) -> String {
    match parent {
        Some(p) if !p.is_empty() => format!("{p}.{name}"),
        _ => name.to_string(),
    }
}

fn register_layer(order: &mut Vec<String>, full_name: &str) {
    if order.iter().any(|existing| existing == full_name) {
        return;
    }
    if let Some((parent, _)) = full_name.rsplit_once('.') {
        if let Some(parent_idx) = order.iter().position(|existing| existing == parent) {
            order.insert(parent_idx, full_name.to_string());
            return;
        }
    }
    order.push(full_name.to_string());
}

fn parse_import_url(header: &str) -> Option<String> {
    let rest = strip_prefix_ascii_ci(header, "@import")?.trim();
    if rest.is_empty() {
        return None;
    }
    let url = if let Some(inner) = strip_prefix_ascii_ci(rest, "url(") {
        let end = find_matching_paren(inner)?;
        unquote(inner[..end].trim()).trim().to_string()
    } else if rest.starts_with('"') || rest.starts_with('\'') {
        let q = rest.as_bytes()[0] as char;
        let end = rest[1..].find(q)?;
        rest[1..1 + end].trim().to_string()
    } else {
        return None;
    };
    (!url.is_empty()).then_some(url)
}

fn parse_layer_header(header: &str) -> Option<&str> {
    let rest = strip_prefix_ascii_ci(header, "@layer")?;
    if rest.is_empty() || rest.as_bytes()[0].is_ascii_whitespace() {
        Some(rest.trim())
    } else {
        None
    }
}

fn parse_block(
    src: &str,
    media: Option<&str>,
    current_layer: Option<&str>,
    anon_layer: &mut usize,
    base_url: Option<&ParsedUrl>,
    sheet: &mut CssSheet,
    rec_depth: usize,
) {
    if rec_depth >= MAX_CSS_DEPTH {
        return;
    }
    let b = src.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let head_start = i;
        let mut quote: Option<u8> = None;
        let mut parens = 0i32;
        let mut brackets = 0i32;
        while i < b.len() {
            if let Some(q) = quote {
                if b[i] == q && (i == 0 || b[i - 1] != b'\\') {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b[i] {
                b'"' | b'\'' => quote = Some(b[i]),
                b'(' => parens += 1,
                b')' => parens = (parens - 1).max(0),
                b'[' => brackets += 1,
                b']' => brackets = (brackets - 1).max(0),
                b'{' | b';' if parens == 0 && brackets == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let header = src[head_start..i].trim();
        if b[i] == b';' {
            if let Some(names) = parse_layer_header(header) {
                for raw_name in names.split(',') {
                    let name = raw_name.trim();
                    if !name.is_empty() {
                        let full = qualify_layer(current_layer, name);
                        register_layer(&mut sheet.layer_order, &full);
                    }
                }
            } else if let Some(url) = parse_import_url(header) {
                sheet.imports.push(url);
            }
            i += 1;
            continue;
        }
        let body_start = i + 1;
        let mut depth = 1usize;
        quote = None;
        parens = 0;
        brackets = 0;
        i += 1;
        while i < b.len() && depth > 0 {
            if let Some(q) = quote {
                if b[i] == q && (i == 0 || b[i - 1] != b'\\') {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b[i] {
                b'"' | b'\'' => quote = Some(b[i]),
                b'(' => parens += 1,
                b')' => parens = (parens - 1).max(0),
                b'[' => brackets += 1,
                b']' => brackets = (brackets - 1).max(0),
                b'{' if parens == 0 && brackets == 0 => depth += 1,
                b'}' if parens == 0 && brackets == 0 => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        let body_end = if depth == 0 { i - 1 } else { i };
        let body = &src[body_start..body_end];
        let header_low = header.to_ascii_lowercase();
        if let Some(cond) = header_low.strip_prefix("@media") {
            let trimmed = cond.trim();
            let combined = match media {
                Some(prev) if !prev.is_empty() && !trimmed.is_empty() => format!("{prev} and {trimmed}"),
                Some(prev) if !prev.is_empty() => prev.to_string(),
                _ => trimmed.to_string(),
            };
            parse_block(body, Some(&combined), current_layer, anon_layer, base_url, sheet, rec_depth + 1);
        } else if header_low == "@font-face" {
            if let Some(ff) = parse_font_face(body) {
                sheet.font_faces.push(ff);
            }
        } else if let Some(layer_name) = parse_layer_header(header) {
            let full = if layer_name.is_empty() {
                let id = *anon_layer;
                *anon_layer += 1;
                qualify_layer(current_layer, &format!("__anon_{id}"))
            } else {
                qualify_layer(current_layer, layer_name)
            };
            register_layer(&mut sheet.layer_order, &full);
            parse_block(body, media, Some(&full), anon_layer, base_url, sheet, rec_depth + 1);
        } else if header_low.starts_with("@supports") {
            parse_block(body, media, current_layer, anon_layer, base_url, sheet, rec_depth + 1);
        } else if header.starts_with('@') {
            continue;
        } else {
            let selectors: Vec<String> = split_top_level(header, ',')
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let mut decls = parse_decls(body);
            if let Some(base) = base_url {
                for d in &mut decls {
                    if matches!(d.prop.as_str(), "background-image" | "background") {
                        d.val = resolve_css_urls(&d.val, base);
                    }
                }
            }
            if !selectors.is_empty() && !decls.is_empty() {
                sheet.rules.push((
                    media.map(String::from),
                    Rule {
                        selectors,
                        decls,
                        layer: current_layer.map(String::from),
                    },
                ));
            }
        }
    }
}

fn is_unresolvable_css_url(raw: &str) -> bool {
    let low = raw.to_ascii_lowercase();
    raw.is_empty()
        || low.starts_with("data:")
        || low.starts_with("blob:")
        || low.starts_with("http:")
        || low.starts_with("https:")
        || low.starts_with("chrome-extension:")
}

fn resolve_css_urls(val: &str, base: &ParsedUrl) -> String {
    let b = val.as_bytes();
    if !b.windows(4).any(|w| w.eq_ignore_ascii_case(b"url(")) {
        return val.to_string();
    }
    let mut paren_closes: Option<HashMap<usize, usize>> = None;
    let mut out = String::with_capacity(val.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut changed = false;
    while i < b.len() {
        if let Some(q) = quote {
            let ch = val[i..].chars().next().unwrap();
            out.push(ch);
            if b[i] == q && (i == 0 || b[i - 1] != b'\\') {
                quote = None;
            }
            i += ch.len_utf8();
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            quote = Some(b[i]);
            out.push(b[i] as char);
            i += 1;
            continue;
        }
        let prev_ident =
            i > 0 && (b[i - 1].is_ascii_alphanumeric() || matches!(b[i - 1], b'-' | b'_'));
        if !prev_ident && i + 4 <= b.len() && b[i..i + 4].eq_ignore_ascii_case(b"url(") {
            if let Some(end) = lookup_matching_paren(val, i + 3, val.len(), &mut paren_closes) {
                let inner = val[i + 4..i + 4 + end].trim();
                let raw = unquote(inner).trim();
                if !is_unresolvable_css_url(raw) {
                    if let Some(resolved) = base.resolve(raw) {
                        let q = if resolved.raw.contains('"') { '\'' } else { '"' };
                        out.push_str("url(");
                        out.push(q);
                        out.push_str(&resolved.raw);
                        out.push(q);
                        out.push(')');
                        i += 4 + end + 1;
                        changed = true;
                        continue;
                    }
                }
                out.push_str(&val[i..i + 4 + end + 1]);
                i += 4 + end + 1;
                continue;
            }
        }
        let ch = val[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if changed { out } else { val.to_string() }
}

fn parse_font_weight(raw: &str) -> Option<u16> {
    let wl = raw.trim().to_ascii_lowercase();
    match wl.as_str() {
        "normal" => Some(400),
        "bold" | "bolder" => Some(700),
        "lighter" => Some(300),
        _ => wl
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 1.0 && *n <= 1000.0)
            .map(|n| (n.round() as u16).clamp(100, 900)),
    }
}

fn parse_font_face(body: &str) -> Option<FontFaceRule> {
    let mut family = String::new();
    let mut src_urls = Vec::new();
    let mut font_weight = 400u16;
    let mut italic = false;
    let mut unicode_range = None;
    for d in parse_decls(body) {
        match d.prop.as_str() {
            "font-family" => {
                let first = split_top_level(&d.val, ',').into_iter().next().unwrap_or("");
                family = unquote(first.trim()).to_string();
            }
            "font-weight" => {
                if let Some(w) = parse_font_weight(&d.val)
                    .or_else(|| d.val.split_whitespace().find_map(parse_font_weight))
                {
                    font_weight = w;
                }
            }
            "font-style" => {
                let sl = d.val.to_ascii_lowercase();
                italic = sl.contains("italic") || sl.contains("oblique");
            }
            "unicode-range" => {
                let trimmed = d.val.trim();
                if !trimmed.is_empty() {
                    unicode_range = Some(trimmed.to_string());
                }
            }
            "src" => {
                for entry in split_top_level(&d.val, ',') {
                    let e = entry.trim();
                    let el = e.to_ascii_lowercase();
                    if let Some(pos) = el.find("url(") {
                        let rest = &e[pos + 4..];
                        if let Some(end) = find_matching_paren(rest) {
                            let url = unquote(rest[..end].trim()).to_string();
                            let tail = rest[end + 1..].to_ascii_lowercase();
                            let fmt = tail.find("format(").and_then(|fp| {
                                let fr = &tail[fp + 7..];
                                let fe = fr.find(')')?;
                                Some(unquote(fr[..fe].trim()).to_string())
                            });
                            if !url.is_empty() {
                                src_urls.push((url, fmt));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (!family.is_empty() && !src_urls.is_empty()).then_some(FontFaceRule {
        family,
        src_urls,
        font_weight,
        italic,
        unicode_range,
    })
}

pub fn parse_decls(src: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    for part in split_decls(src) {
        let Some((prop, raw_val)) = part.split_once(':') else { continue };
        let prop_raw = prop.trim();
        let prop = if prop_raw.starts_with("--") {
            prop_raw.to_string()
        } else {
            prop_raw.to_ascii_lowercase()
        };
        let mut val = raw_val.trim();
        let mut important = false;
        if let Some(stripped) = val.strip_suffix("!important") {
            important = true;
            val = stripped.trim();
        } else if let Some(idx) = val.to_ascii_lowercase().rfind("!important") {
            if idx + 10 == val.len() {
                important = true;
                val = val[..idx].trim();
            }
        }
        if !prop.is_empty() && !val.is_empty() {
            out.push(Decl {
                prop,
                val: val.to_string(),
                important,
            });
        }
    }
    out
}

fn split_decls(src: &str) -> Vec<&str> {
    split_top_level(src, ';')
}

fn split_top_level(src: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut parens = 0i32;
    let mut brackets = 0i32;
    let mut quote: Option<u8> = None;
    let b = src.as_bytes();
    let sep_b = sep as u8;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i = (i + 2).min(b.len());
            continue;
        }
        if let Some(q) = quote {
            if b[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'"' | b'\'' => quote = Some(b[i]),
            b'(' => parens += 1,
            b')' => parens = (parens - 1).max(0),
            b'[' => brackets += 1,
            b']' => brackets = (brackets - 1).max(0),
            c if c == sep_b && parens == 0 && brackets == 0 => {
                out.push(&src[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < src.len() {
        out.push(&src[start..]);
    }
    out
}

fn split_ws_top_level(src: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let start = i;
        let mut parens = 0i32;
        let mut quote: Option<u8> = None;
        while i < b.len() {
            if let Some(q) = quote {
                if b[i] == q && (i == 0 || b[i - 1] != b'\\') {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b[i] {
                b'"' | b'\'' => quote = Some(b[i]),
                b'(' => parens += 1,
                b')' => parens = (parens - 1).max(0),
                c if c.is_ascii_whitespace() && parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        out.push(&src[start..i]);
    }
    out
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut depth = 1i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i = (i + 2).min(b.len());
            continue;
        }
        if let Some(q) = quote {
            if b[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'"' | b'\'' => quote = Some(b[i]),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn compute_paren_closes(s: &str) -> HashMap<usize, usize> {
    let b = s.as_bytes();
    let mut stack: Vec<usize> = Vec::new();
    let mut closes: HashMap<usize, usize> = HashMap::new();
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i = (i + 2).min(b.len());
            continue;
        }
        if let Some(q) = quote {
            if b[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'"' | b'\'' => quote = Some(b[i]),
            b'(' => stack.push(i),
            b')' => {
                if let Some(open) = stack.pop() {
                    closes.insert(open, i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    closes
}

fn lookup_in_paren_map(
    closes: &HashMap<usize, usize>,
    open_idx: usize,
    end_bound: usize,
) -> Option<usize> {
    if closes.is_empty() {
        return None;
    }
    let content_start = open_idx + 1;
    closes
        .get(&open_idx)
        .copied()
        .filter(|&c| c >= content_start && c < end_bound)
        .map(|c| c - content_start)
}

fn lookup_matching_paren(
    root: &str,
    open_idx: usize,
    end_bound: usize,
    paren_closes: &mut Option<HashMap<usize, usize>>,
) -> Option<usize> {
    if let Some(closes) = paren_closes.as_ref() {
        return lookup_in_paren_map(closes, open_idx, end_bound);
    }
    let content_start = open_idx + 1;
    let found = find_matching_paren(&root[content_start..end_bound]);
    match found {
        Some(rel) if rel <= PAREN_MAP_LAZY_THRESHOLD => {}
        _ => {
            *paren_closes = Some(compute_paren_closes(root));
        }
    }
    found
}

fn unquote(s: &str) -> &str {
    let t = s.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''))) {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

pub fn ua_stylesheet() -> CssSheet {
    parse_css(
        r#"
        html, body, div, p, h1, h2, h3, h4, h5, h6, ul, ol, li, dl, dt, dd,
        header, footer, nav, main, section, article, aside, blockquote, pre,
        form, fieldset, figure, figcaption, hr { display: block; }
        head, script, style, meta, link, title, template, noscript { display: none; }
        table { display: table; }
        tr { display: table-row; }
        td, th { display: table-cell; padding: 4px 8px; }
        th { font-weight: bold; }
        li { display: list-item; }
        body { margin: 8px; color: #111111; background-color: #ffffff; font-size: 16px; line-height: 1.45; }
        h1 { font-size: 32px; font-weight: bold; margin: 18px 0 10px 0; line-height: 1.2; }
        h2 { font-size: 24px; font-weight: bold; margin: 16px 0 8px 0; line-height: 1.25; }
        h3 { font-size: 19px; font-weight: bold; margin: 14px 0 6px 0; }
        h4 { font-size: 16px; font-weight: bold; margin: 12px 0 6px 0; }
        h5 { font-size: 14px; font-weight: bold; margin: 10px 0 4px 0; }
        h6 { font-size: 12px; font-weight: bold; margin: 10px 0 4px 0; }
        p { margin: 8px 0; }
        ul, ol { margin: 8px 0; padding-left: 28px; }
        li { margin: 3px 0; }
        blockquote { margin: 10px 24px; padding-left: 12px; border-left: 3px solid #cccccc; color: #444444; }
        pre, code, kbd, samp { font-family: monospace; }
        pre { white-space: pre; padding: 10px; background-color: #f4f4f6; margin: 8px 0; border-radius: 4px; }
        code { background-color: #f4f4f6; padding: 1px 4px; border-radius: 3px; }
        b, strong { font-weight: bold; }
        i, em { font-style: italic; }
        u { text-decoration: underline; }
        s, del { text-decoration: line-through; }
        a { color: #0b57d0; text-decoration: underline; cursor: pointer; }
        hr { margin: 14px 0; border-top: 1px solid #d0d0d5; }
        small { font-size: 13px; }
        button { display: inline-block; padding: 5px 12px; border: 1px solid #999999; border-radius: 4px; background-color: #efefef; cursor: pointer; }
        input { display: inline-block; padding: 4px 8px; border: 1px solid #888888; border-radius: 4px; background-color: #ffffff; cursor: text; }
        textarea { display: inline-block; padding: 6px 8px; border: 1px solid #888888; border-radius: 4px; background-color: #ffffff; cursor: text; }
        img { display: inline-block; }
        iframe { border: 1px solid #888888; }
        [hidden] { display: none; }
        "#,
    )
}

fn build_layer_map(sheets: &[CssSheet]) -> HashMap<&str, usize> {
    let mut map = HashMap::new();
    for sheet in sheets {
        for name in &sheet.layer_order {
            let next = map.len();
            map.entry(name.as_str()).or_insert(next);
        }
    }
    map
}

fn layer_rank(layer: Option<&str>, layer_map: &HashMap<&str, usize>, unlayered: usize) -> usize {
    match layer {
        Some(name) => layer_map.get(name).copied().unwrap_or(0),
        None => unlayered,
    }
}

fn split_pseudo_element(sel: &str) -> (&str, Option<PseudoKind>) {
    let s = sel.trim();
    for (suffix, kind) in [
        ("::before", PseudoKind::Before),
        (":before", PseudoKind::Before),
        ("::after", PseudoKind::After),
        (":after", PseudoKind::After),
    ] {
        if let Some(base) = strip_suffix_ascii_ci(s, suffix) {
            let base = base.trim();
            let base = if base.is_empty() { "*" } else { base };
            return (base, Some(kind));
        }
    }
    (s, None)
}

fn resolve_decl_val<'a>(val: &'a str, vars: &HashMap<String, String>) -> Option<Cow<'a, str>> {
    if contains_ascii_ci(val.as_bytes(), b"var(") {
        resolve_vars(val, vars, 0).map(Cow::Owned)
    } else {
        Some(Cow::Borrowed(val))
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_decl_batch(
    st: &mut ComputedStyle,
    batch: &[&Decl],
    parent_style: &ComputedStyle,
    root_fs: f32,
    vw: f32,
    vh: f32,
) {
    let mut probe_fs = st.font_size;
    for d in batch {
        if d.prop == "font-size" || d.prop == "font" {
            let Some(resolved) = resolve_decl_val(&d.val, &st.vars) else {
                continue;
            };
            let vl = resolved.trim().to_ascii_lowercase();
            if vl == "inherit" || vl == "unset" {
                probe_fs = parent_style.font_size;
            } else if vl == "initial" {
                probe_fs = 16.0;
            } else if d.prop == "font-size" {
                if let Some(sz) = parse_font_size_val(&resolved, parent_style.font_size, root_fs, vw, vh) {
                    probe_fs = sz;
                }
            } else if let Some(pf) = parse_font_shorthand(&resolved, parent_style.font_size, root_fs, vw, vh) {
                probe_fs = pf.size;
            }
        }
    }
    let elem_em = probe_fs;
    for d in batch {
        if !d.prop.starts_with("--") {
            let Some(resolved) = resolve_decl_val(&d.val, &st.vars) else {
                continue;
            };
            let em = if d.prop == "font-size" || d.prop == "font" {
                parent_style.font_size
            } else {
                elem_em
            };
            apply_decl(st, &d.prop, &resolved, parent_style, em, root_fs, vw, vh);
        }
    }
}

pub fn compute_styles(
    doc: &Document,
    sheets: &[CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
) -> Vec<ComputedStyle> {
    compute_styles_ext(doc, sheets, dark, vw, vh, hovered, focused, None)
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_ext(
    doc: &Document,
    sheets: &[CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
) -> Vec<ComputedStyle> {
    let mut styles = vec![ComputedStyle::default(); doc.nodes.len()];
    let ua = ua_stylesheet();
    let layer_map = build_layer_map(sheets);
    compute_node(
        doc,
        doc.root,
        &ua,
        sheets,
        &layer_map,
        dark,
        vw,
        vh,
        hovered,
        focused,
        active,
        16.0,
        &mut styles,
    );
    styles
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn compute_pseudo_styles(
    doc: &Document,
    sheets: &[CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    base_styles: &[ComputedStyle],
) -> PseudoStyles {
    compute_pseudo_styles_ext(doc, sheets, dark, vw, vh, hovered, focused, None, base_styles)
}

#[allow(clippy::too_many_arguments)]
pub fn compute_pseudo_styles_ext(
    doc: &Document,
    sheets: &[CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
    base_styles: &[ComputedStyle],
) -> PseudoStyles {
    let mut out = PseudoStyles::default();
    let layer_map = build_layer_map(sheets);
    let unlayered = layer_map.len();
    let mut pseudo_rules: Vec<(usize, &str, PseudoKind, &Rule)> = Vec::new();
    for sheet in sheets {
        for (media, rule) in &sheet.rules {
            if let Some(m) = media {
                if !media_matches(m, dark, vw, vh) {
                    continue;
                }
            }
            let rank = layer_rank(rule.layer.as_deref(), &layer_map, unlayered);
            for sel in &rule.selectors {
                let (base_sel, pseudo) = split_pseudo_element(sel);
                if let Some(kind) = pseudo {
                    pseudo_rules.push((rank, base_sel, kind, rule));
                }
            }
        }
    }
    if pseudo_rules.is_empty() {
        return out;
    }
    let root_fs = doc
        .document_element()
        .and_then(|id| base_styles.get(id.0))
        .map_or(16.0, |st| st.font_size);

    for idx in 0..doc.nodes.len() {
        let id = NodeId(idx);
        if !matches!(doc.nodes[idx].kind, NodeKind::Element(_)) {
            continue;
        }
        let Some(parent_style) = base_styles.get(idx) else {
            continue;
        };
        if parent_style.display == Display::None {
            continue;
        }
        for kind in [PseudoKind::Before, PseudoKind::After] {
            let mut matched: Vec<((u8, usize, u16, u16, u16), usize, &Decl)> = Vec::new();
            let mut order = 0usize;
            for (rank, base_sel, rkind, rule) in &pseudo_rules {
                if *rkind != kind {
                    continue;
                }
                if selector_matches_pseudo(doc, id, base_sel, hovered, focused, active) {
                    let spec = specificity(base_sel);
                    for d in &rule.decls {
                        let key = if d.important {
                            (1u8, unlayered - *rank, spec.0, spec.1, spec.2)
                        } else {
                            (0u8, *rank, spec.0, spec.1, spec.2)
                        };
                        matched.push((key, order, d));
                        order += 1;
                    }
                }
            }
            if matched.is_empty() {
                continue;
            }
            matched.sort_by_key(|(k, o, _)| (*k, *o));
            let mut st = ComputedStyle::inherit_from(parent_style);
            let ordered: Vec<&Decl> = matched.iter().map(|(_, _, d)| *d).collect();
            for d in &ordered {
                if d.prop.starts_with("--") {
                    insert_custom_var(&mut st.vars, &parent_style.vars, &d.prop, &d.val);
                }
            }
            apply_decl_batch(&mut st, &ordered, parent_style, root_fs, vw, vh);
            if st.content.is_some() && st.display != Display::None {
                match kind {
                    PseudoKind::Before => {
                        out.before.insert(id, st);
                    }
                    PseudoKind::After => {
                        out.after.insert(id, st);
                    }
                }
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn compute_node(
    doc: &Document,
    start_id: NodeId,
    ua: &CssSheet,
    sheets: &[CssSheet],
    layer_map: &HashMap<&str, usize>,
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
    init_root_fs: f32,
    styles: &mut [ComputedStyle],
) {
    compute_subtree(
        doc,
        start_id,
        ua,
        sheets,
        layer_map,
        dark,
        vw,
        vh,
        hovered,
        focused,
        active,
        init_root_fs,
        0,
        styles,
    );
}

#[allow(clippy::too_many_arguments)]
fn compute_subtree(
    doc: &Document,
    start_id: NodeId,
    ua: &CssSheet,
    sheets: &[CssSheet],
    layer_map: &HashMap<&str, usize>,
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
    init_root_fs: f32,
    shadow_depth: usize,
    styles: &mut [ComputedStyle],
) {
    let mut work: Vec<(NodeId, f32)> = vec![(start_id, init_root_fs)];
    while let Some((id, root_fs)) = work.pop() {
        let parent_style = doc.nodes[id.0]
            .parent
            .map(|p| styles[p.0].clone())
            .unwrap_or_else(|| ComputedStyle {
                display: Display::Block,
                background: Color::WHITE,
                ..ComputedStyle::default()
            });

        let mut st = ComputedStyle::inherit_from(&parent_style);

        if matches!(doc.nodes[id.0].kind, NodeKind::Element(_)) {
            let unlayered = layer_map.len();
            let mut matched: Vec<((u8, usize, u16, u16, u16), usize, &Decl)> = Vec::new();
            let mut order = 0usize;
            for (origin, sheet) in std::iter::once((0u8, ua)).chain(sheets.iter().map(|s| (1u8, s))) {
                for (media, rule) in &sheet.rules {
                    if let Some(m) = media {
                        if !media_matches(m, dark, vw, vh) {
                            continue;
                        }
                    }
                    let rank = if origin == 0 {
                        0
                    } else {
                        layer_rank(rule.layer.as_deref(), layer_map, unlayered)
                    };
                    for sel in &rule.selectors {
                        if split_pseudo_element(sel).1.is_some() {
                            continue;
                        }
                        if selector_matches_pseudo(doc, id, sel, hovered, focused, active) {
                            let spec = specificity(sel);
                            for d in &rule.decls {
                                let (weight, lkey) = if d.important {
                                    let lk = if origin == 0 { 0 } else { unlayered - rank };
                                    (2 + origin, lk)
                                } else {
                                    (origin, rank)
                                };
                                matched.push(((weight, lkey, spec.0, spec.1, spec.2), order, d));
                                order += 1;
                            }
                        }
                    }
                }
            }
            matched.sort_by_key(|(k, o, _)| (*k, *o));
            let inline_decls = doc
                .elem(id)
                .and_then(|e| e.get_attr("style"))
                .map(parse_decls)
                .unwrap_or_default();

            let mut ua_normal: Vec<&Decl> = Vec::new();
            let mut after_pres: Vec<&Decl> = Vec::new();
            for ((weight, _, _, _, _), _, d) in &matched {
                if !d.important && *weight == 0 {
                    ua_normal.push(d);
                } else if !d.important {
                    after_pres.push(d);
                }
            }
            for d in inline_decls.iter().filter(|d| !d.important) {
                after_pres.push(d);
            }
            for ((weight, _, _, _, _), _, d) in &matched {
                if d.important && *weight == 2 {
                    after_pres.push(d);
                }
            }
            for ((weight, _, _, _, _), _, d) in &matched {
                if d.important && *weight == 3 {
                    after_pres.push(d);
                }
            }
            for d in inline_decls.iter().filter(|d| d.important) {
                after_pres.push(d);
            }

            for d in ua_normal.iter().chain(after_pres.iter()) {
                if d.prop.starts_with("--") {
                    insert_custom_var(&mut st.vars, &parent_style.vars, &d.prop, &d.val);
                }
            }

            apply_decl_batch(&mut st, &ua_normal, &parent_style, root_fs, vw, vh);
            apply_presentational_attrs(doc, id, &mut st);
            apply_decl_batch(&mut st, &after_pres, &parent_style, root_fs, vw, vh);
        }

        let next_root_fs = if doc.elem(id).is_some_and(|e| e.tag == "html") {
            st.font_size
        } else {
            root_fs
        };
        styles[id.0] = st;

        if shadow_depth < 16 {
            if let Some(sr) = doc.nodes[id.0].shadow_root {
                let shadow_sheets: Vec<CssSheet> = doc
                    .shadow_styles(sr)
                    .into_iter()
                    .map(|s| parse_css(&s))
                    .collect();
                let shadow_layers = build_layer_map(&shadow_sheets);
                styles[sr.0] = ComputedStyle::inherit_from(&styles[id.0]);
                for &child in &doc.nodes[sr.0].children {
                    compute_subtree(
                        doc,
                        child,
                        ua,
                        &shadow_sheets,
                        &shadow_layers,
                        dark,
                        vw,
                        vh,
                        hovered,
                        focused,
                        active,
                        next_root_fs,
                        shadow_depth + 1,
                        styles,
                    );
                }
            }
        }

        for &child in doc.nodes[id.0].children.iter().rev() {
            work.push((child, next_root_fs));
        }
    }
}

fn apply_presentational_attrs(doc: &Document, id: NodeId, st: &mut ComputedStyle) {
    let Some(e) = doc.elem(id) else { return };
    if let Some(bg) = e.get_attr("bgcolor") {
        if let Some(c) = parse_color(bg) {
            st.background = c;
        }
    }
    if let Some(align) = e.get_attr("align") {
        match align.trim().to_ascii_lowercase().as_str() {
            "center" => st.text_align = TextAlign::Center,
            "right" => st.text_align = TextAlign::Right,
            _ => st.text_align = TextAlign::Left,
        }
    }
    if e.tag == "img" {
        if let Some(w) = e
            .get_attr("width")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
        {
            st.width = SizeVal::Px(w);
        }
        if let Some(h) = e
            .get_attr("height")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
        {
            st.height = SizeVal::Px(h);
        }
    }
}

fn var_refs_name(val: &str, name: &str, depth: usize) -> bool {
    let mut paren_closes: Option<HashMap<usize, usize>> = None;
    var_refs_name_inner(val, 0, val.len(), name, depth, &mut paren_closes)
}

fn var_refs_name_inner(
    root: &str,
    start: usize,
    end_bound: usize,
    name: &str,
    depth: usize,
    paren_closes: &mut Option<HashMap<usize, usize>>,
) -> bool {
    if depth >= 16 {
        return false;
    }
    let val = &root[start..end_bound];
    let bytes = val.as_bytes();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        let prev_is_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'-' | b'_'));
        if !prev_is_ident && bytes[i..i + 4].eq_ignore_ascii_case(b"var(") {
            if let Some(end) =
                lookup_matching_paren(root, start + i + 3, end_bound, paren_closes)
            {
                let inner_start = start + i + 4;
                let inner = &root[inner_start..inner_start + end];
                let (vname, fallback) = split_first_top_level_comma(inner);
                if vname.trim() == name
                    || fallback.is_some_and(|fb| {
                        let fb_start = inner_start + vname.len() + 1;
                        var_refs_name_inner(
                            root,
                            fb_start,
                            fb_start + fb.len(),
                            name,
                            depth + 1,
                            paren_closes,
                        )
                    })
                {
                    return true;
                }
                i += 4 + end + 1;
                continue;
            }
        }
        let ch = val[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    false
}

fn insert_custom_var(
    vars: &mut HashMap<String, String>,
    parent_vars: &HashMap<String, String>,
    prop: &str,
    val: &str,
) {
    if val.len() > MAX_CSS_VAR_LEN {
        return;
    }
    if var_refs_name(val, prop, 0) {
        if let Some(resolved) = resolve_vars(val, parent_vars, 0) {
            if resolved.len() <= MAX_CSS_VAR_LEN {
                vars.insert(prop.to_string(), resolved);
            }
        }
    } else {
        vars.insert(prop.to_string(), val.to_string());
    }
}

struct VarResolveCtx<'a> {
    vars: &'a HashMap<String, String>,
    rem_bytes: usize,
    rem_steps: usize,
    rem_scan_bytes: usize,
    root_parens: Option<HashMap<usize, usize>>,
    var_parens: HashMap<&'a str, HashMap<usize, usize>>,
}

impl<'a> VarResolveCtx<'a> {
    fn charge_scan(&mut self, bytes: usize) -> Result<(), ()> {
        if bytes > self.rem_scan_bytes {
            self.rem_scan_bytes = 0;
            return Err(());
        }
        self.rem_scan_bytes -= bytes;
        Ok(())
    }

    fn lookup_paren(
        &mut self,
        root: &str,
        open_idx: usize,
        end_bound: usize,
        root_var_key: Option<&'a str>,
    ) -> Result<Option<usize>, ()> {
        let cached = match root_var_key {
            Some(k) => self.var_parens.get(k),
            None => self.root_parens.as_ref(),
        };
        if let Some(closes) = cached {
            return Ok(lookup_in_paren_map(closes, open_idx, end_bound));
        }
        if self.rem_scan_bytes == 0 {
            return Err(());
        }
        let content_start = open_idx + 1;
        let found = find_matching_paren(&root[content_start..end_bound]);
        let scanned = found.map_or(end_bound - content_start, |rel| rel + 1);
        self.charge_scan(scanned)?;
        match found {
            Some(rel) if rel <= PAREN_MAP_LAZY_THRESHOLD => {}
            _ => {
                self.charge_scan(root.len())?;
                let map = compute_paren_closes(root);
                match root_var_key {
                    Some(k) => {
                        self.var_parens.insert(k, map);
                    }
                    None => {
                        self.root_parens = Some(map);
                    }
                }
            }
        }
        Ok(found)
    }
}

fn resolve_vars(val: &str, vars: &HashMap<String, String>, depth: u8) -> Option<String> {
    let mut ctx = VarResolveCtx {
        vars,
        rem_bytes: MAX_CSS_VAR_LEN,
        rem_steps: MAX_CSS_VAR_EXPANSIONS,
        rem_scan_bytes: MAX_CSS_VAR_SCAN_BYTES,
        root_parens: None,
        var_parens: HashMap::new(),
    };
    resolve_vars_inner(val, 0, val.len(), None, depth, &mut ctx)
        .ok()
        .flatten()
}

fn resolve_vars_inner<'a>(
    root: &str,
    start: usize,
    end_bound: usize,
    root_var_key: Option<&'a str>,
    depth: u8,
    ctx: &mut VarResolveCtx<'a>,
) -> Result<Option<String>, ()> {
    if depth >= 16 {
        return Ok(None);
    }
    let val = &root[start..end_bound];
    if val.len() > MAX_CSS_VAR_LEN || ctx.rem_steps == 0 || ctx.rem_scan_bytes == 0 {
        return Err(());
    }
    ctx.rem_steps -= 1;
    if val.len() < 5 {
        ctx.charge_scan(val.len())?;
        if val.len() > ctx.rem_bytes {
            return Err(());
        }
        ctx.rem_bytes -= val.len();
        return Ok(Some(val.to_string()));
    }
    let bytes = val.as_bytes();
    let mut out = String::with_capacity(val.len());
    let mut i = 0usize;
    let mut changed = false;
    while i < bytes.len() {
        let prev_is_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'-' | b'_'));
        if !prev_is_ident
            && i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"var(")
        {
            if let Some(end) = ctx.lookup_paren(root, start + i + 3, end_bound, root_var_key)? {
                ctx.charge_scan(5)?;
                let inner_start = start + i + 4;
                let inner = &root[inner_start..inner_start + end];
                let (name, fallback) = split_first_top_level_comma(inner);
                ctx.charge_scan(name.len() + usize::from(fallback.is_some()))?;
                let found_var = ctx.vars.get_key_value(name.trim()).and_then(|(k, v)| {
                    let raw = v.trim();
                    (!raw.is_empty()).then_some((k.as_str(), raw))
                });
                let mut replaced = match found_var {
                    Some((var_key, raw)) => {
                        resolve_vars_inner(raw, 0, raw.len(), Some(var_key), depth + 1, ctx)?
                    }
                    None => None,
                };
                if replaced.is_none() {
                    if let Some(fb) = fallback {
                        let fb_start = inner_start + name.len() + 1;
                        let fb_trim_start = fb.trim_start();
                        let lead = fb.len() - fb_trim_start.len();
                        let fb_trimmed = fb_trim_start.trim_end();
                        let trimmed_start = fb_start + lead;
                        ctx.charge_scan(fb.len() - fb_trimmed.len())?;
                        replaced = resolve_vars_inner(
                            root,
                            trimmed_start,
                            trimmed_start + fb_trimmed.len(),
                            root_var_key,
                            depth + 1,
                            ctx,
                        )?;
                    }
                }
                let Some(rep) = replaced else {
                    return Ok(None);
                };
                if out.len().saturating_add(rep.len()) > MAX_CSS_VAR_LEN {
                    return Err(());
                }
                out.push_str(&rep);
                i += 4 + end + 1;
                changed = true;
                continue;
            }
        }
        let ch = val[i..].chars().next().unwrap();
        let clen = ch.len_utf8();
        ctx.charge_scan(clen)?;
        if clen > ctx.rem_bytes || out.len().saturating_add(clen) > MAX_CSS_VAR_LEN {
            return Err(());
        }
        ctx.rem_bytes -= clen;
        out.push(ch);
        i += clen;
    }
    Ok(Some(if changed { out } else { val.to_string() }))
}

fn split_first_top_level_comma(s: &str) -> (&str, Option<&str>) {
    let b = s.as_bytes();
    let mut parens = 0i32;
    let mut brackets = 0i32;
    let mut quote: Option<u8> = None;
    for i in 0..b.len() {
        if let Some(q) = quote {
            if b[i] == q && (i == 0 || b[i - 1] != b'\\') {
                quote = None;
            }
            continue;
        }
        match b[i] {
            b'"' | b'\'' => quote = Some(b[i]),
            b'(' => parens += 1,
            b')' => parens = (parens - 1).max(0),
            b'[' => brackets += 1,
            b']' => brackets = (brackets - 1).max(0),
            b',' if parens == 0 && brackets == 0 => return (&s[..i], Some(&s[i + 1..])),
            _ => {}
        }
    }
    (s, None)
}

pub fn media_matches(cond: &str, dark: bool, vw: f32, vh: f32) -> bool {
    let low = cond.to_ascii_lowercase();
    split_top_level(&low, ',')
        .into_iter()
        .any(|group| media_group_matches(group.trim(), dark, vw, vh))
}

fn media_group_matches(low: &str, dark: bool, vw: f32, vh: f32) -> bool {
    if low.is_empty() {
        return true;
    }
    for part in low.split(" and ") {
        let p = part.trim();
        if p.contains("prefers-color-scheme") {
            if p.contains("dark") && !dark {
                return false;
            }
            if p.contains("light") && dark {
                return false;
            }
        }
        if let Some(px) = extract_media_px(p, "max-width:") {
            if vw > px {
                return false;
            }
        }
        if let Some(px) = extract_media_px(p, "min-width:") {
            if vw < px {
                return false;
            }
        }
        if let Some(px) = extract_media_px(p, "max-height:") {
            if vh > px {
                return false;
            }
        }
        if let Some(px) = extract_media_px(p, "min-height:") {
            if vh < px {
                return false;
            }
        }
        if let Some(orient) = extract_media_ident(p, "orientation:") {
            match orient {
                "portrait" if vh < vw => return false,
                "landscape" if vw <= vh => return false,
                _ => {}
            }
        }
        if !p.starts_with("not ") && p.contains("print") && !p.contains("screen") {
            return false;
        }
    }
    true
}

fn extract_media_ident<'a>(low: &'a str, needle: &str) -> Option<&'a str> {
    let idx = low.find(needle)?;
    let rest = low[idx + needle.len()..].trim();
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .unwrap_or(rest.len());
    (end > 0).then_some(&rest[..end])
}

fn extract_media_px(low: &str, needle: &str) -> Option<f32> {
    let idx = low.find(needle)?;
    let rest = low[idx + needle.len()..].trim();
    let num_end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
    let val = rest[..num_end].parse::<f32>().ok()?;
    let unit = rest[num_end..].trim();
    let px = if unit.starts_with("rem") || unit.starts_with("em") {
        val * 16.0
    } else {
        val
    };
    px.is_finite().then_some(px)
}

fn selector_matches_pseudo(
    doc: &Document,
    id: NodeId,
    sel: &str,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
) -> bool {
    doc.matches_selector_with_state(id, sel, hovered, focused, active)
}

fn skip_css_escape(sel: &str, i: &mut usize) {
    let b = sel.as_bytes();
    if *i >= b.len() || b[*i] != b'\\' {
        return;
    }
    *i += 1;
    if *i >= b.len() {
        return;
    }
    if b[*i].is_ascii_hexdigit() {
        let mut count = 0usize;
        while *i < b.len() && count < 6 && b[*i].is_ascii_hexdigit() {
            *i += 1;
            count += 1;
        }
        if *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
            if b[*i] == b'\r' && *i + 1 < b.len() && b[*i + 1] == b'\n' {
                *i += 2;
            } else {
                *i += 1;
            }
        }
    } else {
        *i += sel[*i..].chars().next().map_or(1, char::len_utf8);
    }
}

fn skip_css_ident(sel: &str, i: &mut usize) {
    let b = sel.as_bytes();
    while *i < b.len() {
        if b[*i] == b'\\' {
            skip_css_escape(sel, i);
        } else if b[*i].is_ascii_alphanumeric() || matches!(b[*i], b'-' | b'_') || b[*i] >= 0x80 {
            *i += 1;
        } else {
            break;
        }
    }
}

fn max_selector_list_specificity(list: &str, depth: usize) -> (u16, u16, u16) {
    if depth >= MAX_CSS_DEPTH {
        return (0, 0, 0);
    }
    let mut best = (0u16, 0u16, 0u16);
    for part in split_top_level(list, ',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            let sp = specificity_single(trimmed, depth);
            if sp > best {
                best = sp;
            }
        }
    }
    best
}

fn split_nth_of_selector(inner: &str) -> Option<&str> {
    let b = inner.as_bytes();
    let mut parens = 0i32;
    let mut brackets = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            skip_css_escape(inner, &mut i);
            continue;
        }
        if let Some(q) = quote {
            if b[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'"' | b'\'' => quote = Some(b[i]),
            b'(' => parens += 1,
            b')' => parens = (parens - 1).max(0),
            b'[' => brackets += 1,
            b']' => brackets = (brackets - 1).max(0),
            _ if parens == 0 && brackets == 0 => {
                if i + 2 <= b.len()
                    && b[i..i + 2].eq_ignore_ascii_case(b"of")
                    && (i == 0 || b[i - 1].is_ascii_whitespace())
                    && i + 2 < b.len()
                    && b[i + 2].is_ascii_whitespace()
                {
                    let rest = inner[i + 2..].trim();
                    if !rest.is_empty() {
                        return Some(rest);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn specificity_single(sel: &str, depth: usize) -> (u16, u16, u16) {
    if depth >= MAX_CSS_DEPTH {
        return (0, 0, 0);
    }
    let mut ids = 0u16;
    let mut classes = 0u16;
    let mut tags = 0u16;
    let b = sel.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'#' => {
                ids = ids.saturating_add(1);
                i += 1;
                skip_css_ident(sel, &mut i);
            }
            b'.' => {
                classes = classes.saturating_add(1);
                i += 1;
                skip_css_ident(sel, &mut i);
            }
            b':' => {
                let double = i + 1 < b.len() && b[i + 1] == b':';
                i += if double { 2 } else { 1 };
                let start = i;
                skip_css_ident(sel, &mut i);
                let name = &sel[start..i];
                let fn_inner = if i < b.len() && b[i] == b'(' {
                    let after = &sel[i + 1..];
                    if let Some(close) = find_matching_paren(after) {
                        let inner = &after[..close];
                        i = i + 1 + close + 1;
                        Some(inner)
                    } else {
                        let inner = after;
                        i = b.len();
                        Some(inner)
                    }
                } else {
                    None
                };
                if double {
                    tags = tags.saturating_add(1);
                    if let Some(inner) = fn_inner {
                        if name.eq_ignore_ascii_case("slotted") {
                            let (a, c, t) = max_selector_list_specificity(inner, depth + 1);
                            ids = ids.saturating_add(a);
                            classes = classes.saturating_add(c);
                            tags = tags.saturating_add(t);
                        }
                    }
                } else if let Some(inner) = fn_inner {
                    if name.eq_ignore_ascii_case("where") {
                        // :where() always contributes (0, 0, 0)
                    } else if name.eq_ignore_ascii_case("is")
                        || name.eq_ignore_ascii_case("not")
                        || name.eq_ignore_ascii_case("has")
                        || name.eq_ignore_ascii_case("matches")
                        || name.eq_ignore_ascii_case("-webkit-any")
                        || name.eq_ignore_ascii_case("-moz-any")
                    {
                        let (a, c, t) = max_selector_list_specificity(inner, depth + 1);
                        ids = ids.saturating_add(a);
                        classes = classes.saturating_add(c);
                        tags = tags.saturating_add(t);
                    } else if name.eq_ignore_ascii_case("nth-child")
                        || name.eq_ignore_ascii_case("nth-last-child")
                        || name.eq_ignore_ascii_case("nth-of-type")
                        || name.eq_ignore_ascii_case("nth-last-of-type")
                    {
                        classes = classes.saturating_add(1);
                        if let Some(of_sel) = split_nth_of_selector(inner) {
                            let (a, c, t) = max_selector_list_specificity(of_sel, depth + 1);
                            ids = ids.saturating_add(a);
                            classes = classes.saturating_add(c);
                            tags = tags.saturating_add(t);
                        }
                    } else if name.eq_ignore_ascii_case("host")
                        || name.eq_ignore_ascii_case("host-context")
                    {
                        classes = classes.saturating_add(1);
                        let (a, c, t) = max_selector_list_specificity(inner, depth + 1);
                        ids = ids.saturating_add(a);
                        classes = classes.saturating_add(c);
                        tags = tags.saturating_add(t);
                    } else {
                        classes = classes.saturating_add(1);
                    }
                } else if name.eq_ignore_ascii_case("before")
                    || name.eq_ignore_ascii_case("after")
                    || name.eq_ignore_ascii_case("first-line")
                    || name.eq_ignore_ascii_case("first-letter")
                {
                    tags = tags.saturating_add(1);
                } else {
                    classes = classes.saturating_add(1);
                }
            }
            b'[' => {
                classes = classes.saturating_add(1);
                i += 1;
                let mut quote: Option<u8> = None;
                while i < b.len() {
                    if b[i] == b'\\' {
                        skip_css_escape(sel, &mut i);
                        continue;
                    }
                    if let Some(q) = quote {
                        if b[i] == q {
                            quote = None;
                        }
                        i += 1;
                        continue;
                    }
                    if b[i] == b'"' || b[i] == b'\'' {
                        quote = Some(b[i]);
                        i += 1;
                        continue;
                    }
                    if b[i] == b']' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'\\' => {
                tags = tags.saturating_add(1);
                skip_css_ident(sel, &mut i);
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 => {
                tags = tags.saturating_add(1);
                skip_css_ident(sel, &mut i);
            }
            _ => i += 1,
        }
    }
    (ids, classes, tags)
}

pub fn specificity(sel: &str) -> (u16, u16, u16) {
    max_selector_list_specificity(sel, 0)
}

fn is_inherited_prop(prop: &str) -> bool {
    matches!(
        prop,
        "color"
            | "font"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-family"
            | "line-height"
            | "text-align"
            | "text-decoration"
            | "text-decoration-line"
            | "white-space"
            | "visibility"
            | "cursor"
            | "fill"
            | "stroke"
    )
}

fn copy_prop(st: &mut ComputedStyle, prop: &str, src: &ComputedStyle) {
    match prop {
        "display" => st.display = src.display,
        "position" => st.position = src.position,
        "top" => {
            st.top = src.top;
            st.top_calc = src.top_calc.clone();
        }
        "right" => {
            st.right = src.right;
            st.right_calc = src.right_calc.clone();
        }
        "bottom" => {
            st.bottom = src.bottom;
            st.bottom_calc = src.bottom_calc.clone();
        }
        "left" => {
            st.left = src.left;
            st.left_calc = src.left_calc.clone();
        }
        "inset" => {
            st.top = src.top;
            st.right = src.right;
            st.bottom = src.bottom;
            st.left = src.left;
            st.top_calc = src.top_calc.clone();
            st.right_calc = src.right_calc.clone();
            st.bottom_calc = src.bottom_calc.clone();
            st.left_calc = src.left_calc.clone();
        }
        "z-index" => st.z_index = src.z_index,
        "float" => st.float = src.float,
        "clear" => st.clear = src.clear,
        "overflow" => {
            st.overflow_x = src.overflow_x;
            st.overflow_y = src.overflow_y;
        }
        "overflow-x" => st.overflow_x = src.overflow_x,
        "overflow-y" => st.overflow_y = src.overflow_y,
        "color" => st.color = src.color,
        "background" => {
            st.background = src.background;
            st.background_image = src.background_image.clone();
            st.background_size = src.background_size;
            st.background_repeat = src.background_repeat;
            st.bg_pos_x = src.bg_pos_x;
            st.bg_pos_y = src.bg_pos_y;
        }
        "background-color" => st.background = src.background,
        "background-image" => st.background_image = src.background_image.clone(),
        "background-size" => st.background_size = src.background_size,
        "background-repeat" => st.background_repeat = src.background_repeat,
        "background-position" => {
            st.bg_pos_x = src.bg_pos_x;
            st.bg_pos_y = src.bg_pos_y;
        }
        "background-position-x" => st.bg_pos_x = src.bg_pos_x,
        "background-position-y" => st.bg_pos_y = src.bg_pos_y,
        "fill" => st.svg_fill = src.svg_fill.clone(),
        "stroke" => st.svg_stroke = src.svg_stroke.clone(),
        "visibility" => st.visibility = src.visibility,
        "object-fit" => st.object_fit = src.object_fit,
        "text-overflow" => st.text_overflow_ellipsis = src.text_overflow_ellipsis,
        "aspect-ratio" => st.aspect_ratio = src.aspect_ratio,
        "box-shadow" => st.box_shadows = src.box_shadows.clone(),
        "content" => st.content = src.content.clone(),
        "font" => {
            st.font_size = src.font_size;
            st.font_weight = src.font_weight;
            st.font_bold = src.font_bold;
            st.font_italic = src.font_italic;
            st.font_family = src.font_family.clone();
            st.font_mono = src.font_mono;
            st.line_height = src.line_height;
        }
        "font-size" => st.font_size = src.font_size,
        "font-weight" => {
            st.font_weight = src.font_weight;
            st.font_bold = src.font_bold;
        }
        "font-style" => st.font_italic = src.font_italic,
        "font-family" => {
            st.font_family = src.font_family.clone();
            st.font_mono = src.font_mono;
        }
        "line-height" => st.line_height = src.line_height,
        "text-align" => st.text_align = src.text_align,
        "text-decoration" | "text-decoration-line" => st.text_deco = src.text_deco,
        "white-space" => st.white_space = src.white_space,
        "margin" => {
            st.margin = src.margin;
            st.margin_auto_x = src.margin_auto_x;
            st.margin_auto_left = src.margin_auto_left;
            st.margin_auto_right = src.margin_auto_right;
        }
        "margin-top" => st.margin.top = src.margin.top,
        "margin-right" => {
            st.margin.right = src.margin.right;
            st.margin_auto_right = src.margin_auto_right;
            st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
        }
        "margin-bottom" => st.margin.bottom = src.margin.bottom,
        "margin-left" => {
            st.margin.left = src.margin.left;
            st.margin_auto_left = src.margin_auto_left;
            st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
        }
        "padding" => st.padding = src.padding,
        "padding-top" => st.padding.top = src.padding.top,
        "padding-right" => st.padding.right = src.padding.right,
        "padding-bottom" => st.padding.bottom = src.padding.bottom,
        "padding-left" => st.padding.left = src.padding.left,
        "box-sizing" => st.box_sizing_border = src.box_sizing_border,
        "border" => {
            st.border_width = src.border_width;
            st.border_color = src.border_color;
            st.border_colors = src.border_colors;
        }
        "border-top" => {
            st.border_width.top = src.border_width.top;
            st.border_colors[0] = src.border_colors[0];
        }
        "border-right" => {
            st.border_width.right = src.border_width.right;
            st.border_colors[1] = src.border_colors[1];
        }
        "border-bottom" => {
            st.border_width.bottom = src.border_width.bottom;
            st.border_colors[2] = src.border_colors[2];
        }
        "border-left" => {
            st.border_width.left = src.border_width.left;
            st.border_colors[3] = src.border_colors[3];
        }
        "border-color" => {
            st.border_color = src.border_color;
            st.border_colors = src.border_colors;
        }
        "border-top-color" => {
            st.border_colors[0] = src.border_colors[0];
            st.border_color = src.border_colors[0];
        }
        "border-right-color" => {
            st.border_colors[1] = src.border_colors[1];
            st.border_color = src.border_colors[1];
        }
        "border-bottom-color" => {
            st.border_colors[2] = src.border_colors[2];
            st.border_color = src.border_colors[2];
        }
        "border-left-color" => {
            st.border_colors[3] = src.border_colors[3];
            st.border_color = src.border_colors[3];
        }
        "border-radius"
        | "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-left-radius"
        | "border-bottom-right-radius" => {
            st.border_radius = src.border_radius;
            st.border_radius_pct = src.border_radius_pct;
        }
        "width" => {
            st.width = src.width;
            st.width_calc = src.width_calc.clone();
        }
        "max-width" => {
            st.max_width = src.max_width;
            st.max_width_calc = src.max_width_calc.clone();
        }
        "min-width" => {
            st.min_width = src.min_width;
            st.min_width_calc = src.min_width_calc.clone();
        }
        "height" => {
            st.height = src.height;
            st.height_calc = src.height_calc.clone();
        }
        "max-height" => {
            st.max_height = src.max_height;
            st.max_height_calc = src.max_height_calc.clone();
        }
        "min-height" => {
            st.min_height = src.min_height;
            st.min_height_calc = src.min_height_calc.clone();
        }
        "flex-direction" => st.flex_dir = src.flex_dir,
        "flex-wrap" => st.flex_wrap = src.flex_wrap,
        "flex-grow" => st.flex_grow = src.flex_grow,
        "flex-shrink" => st.flex_shrink = src.flex_shrink,
        "flex-basis" => {
            st.flex_basis = src.flex_basis;
            st.flex_basis_calc = src.flex_basis_calc.clone();
        }
        "flex" => {
            st.flex_grow = src.flex_grow;
            st.flex_shrink = src.flex_shrink;
            st.flex_basis = src.flex_basis;
            st.flex_basis_calc = src.flex_basis_calc.clone();
        }
        "order" => st.order = src.order,
        "justify-content" => st.justify = src.justify,
        "align-items" => st.align = src.align,
        "justify-items" => st.justify_items = src.justify_items,
        "justify-self" => st.justify_self = src.justify_self,
        "align-self" => st.align_self = src.align_self,
        "gap" => {
            st.row_gap = src.row_gap;
            st.col_gap = src.col_gap;
        }
        "column-gap" => st.col_gap = src.col_gap,
        "row-gap" => st.row_gap = src.row_gap,
        "grid-template-columns" => st.grid_template_cols = src.grid_template_cols.clone(),
        "grid-template-rows" => st.grid_template_rows = src.grid_template_rows.clone(),
        "grid-auto-rows" => st.grid_auto_rows = src.grid_auto_rows.clone(),
        "grid-column" => st.grid_col = src.grid_col,
        "grid-row" => st.grid_row = src.grid_row,
        "cursor" => st.cursor = src.cursor,
        "opacity" => st.opacity = src.opacity,
        "transform" => st.transform = src.transform.clone(),
        "transform-origin" => st.transform_origin = src.transform_origin,
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_decl(
    st: &mut ComputedStyle,
    prop: &str,
    val: &str,
    parent: &ComputedStyle,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) {
    let v = val.trim();
    if v.is_empty() {
        return;
    }
    let vl = v.to_ascii_lowercase();
    if vl == "inherit" {
        copy_prop(st, prop, parent);
        return;
    }
    if vl == "initial" {
        let def = ComputedStyle::default();
        copy_prop(st, prop, &def);
        return;
    }
    if vl == "unset" {
        if is_inherited_prop(prop) {
            copy_prop(st, prop, parent);
        } else {
            let def = ComputedStyle::default();
            copy_prop(st, prop, &def);
        }
        return;
    }
    match prop {
        "display" => {
            st.display = match vl.as_str() {
                "none" => Display::None,
                "block" | "flow-root" => Display::Block,
                "inline" => Display::Inline,
                "inline-block" => Display::InlineBlock,
                "flex" | "inline-flex" => Display::Flex,
                "grid" | "inline-grid" => Display::Grid,
                "table" => Display::Table,
                "table-row" => Display::TableRow,
                "table-cell" => Display::TableCell,
                "list-item" => Display::ListItem,
                _ => st.display,
            };
        }
        "position" => {
            st.position = match vl.as_str() {
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => Position::Static,
            };
        }
        "top" => set_size_and_calc(&mut st.top, &mut st.top_calc, v, em, rem, vw, vh),
        "right" => set_size_and_calc(&mut st.right, &mut st.right_calc, v, em, rem, vw, vh),
        "bottom" => set_size_and_calc(&mut st.bottom, &mut st.bottom_calc, v, em, rem, vw, vh),
        "left" => set_size_and_calc(&mut st.left, &mut st.left_calc, v, em, rem, vw, vh),
        "inset" => {
            let toks = split_ws_top_level(v);
            let sz = |i: usize| parse_size_and_calc(toks[i], em, rem, vw, vh);
            match toks.len() {
                1 => {
                    let (a, ac) = sz(0);
                    st.top = a;
                    st.right = a;
                    st.bottom = a;
                    st.left = a;
                    st.top_calc = ac.clone();
                    st.right_calc = ac.clone();
                    st.bottom_calc = ac.clone();
                    st.left_calc = ac;
                }
                2 => {
                    let ((tb, tbc), (lr, lrc)) = (sz(0), sz(1));
                    st.top = tb;
                    st.right = lr;
                    st.bottom = tb;
                    st.left = lr;
                    st.top_calc = tbc.clone();
                    st.right_calc = lrc.clone();
                    st.bottom_calc = tbc;
                    st.left_calc = lrc;
                }
                3 => {
                    let (t, tc) = sz(0);
                    let (lr, lrc) = sz(1);
                    let (b, bc) = sz(2);
                    st.top = t;
                    st.right = lr;
                    st.left = lr;
                    st.bottom = b;
                    st.top_calc = tc;
                    st.right_calc = lrc.clone();
                    st.left_calc = lrc;
                    st.bottom_calc = bc;
                }
                4 => {
                    let (t, tc) = sz(0);
                    let (r, rc) = sz(1);
                    let (b, bc) = sz(2);
                    let (l, lc) = sz(3);
                    st.top = t;
                    st.right = r;
                    st.bottom = b;
                    st.left = l;
                    st.top_calc = tc;
                    st.right_calc = rc;
                    st.bottom_calc = bc;
                    st.left_calc = lc;
                }
                _ => {}
            }
        }
        "z-index" => {
            st.z_index = if vl == "auto" { None } else { vl.parse::<i32>().ok() };
        }
        "float" => {
            st.float = match vl.as_str() {
                "left" => Float::Left,
                "right" => Float::Right,
                _ => Float::None,
            };
        }
        "clear" => {
            st.clear = match vl.as_str() {
                "left" => Clear::Left,
                "right" => Clear::Right,
                "both" => Clear::Both,
                _ => Clear::None,
            };
        }
        "overflow" => {
            let ov = parse_overflow(&vl);
            st.overflow_x = ov;
            st.overflow_y = ov;
        }
        "overflow-x" => st.overflow_x = parse_overflow(&vl),
        "overflow-y" => st.overflow_y = parse_overflow(&vl),
        "color" => {
            if vl == "currentcolor" {
                st.color = parent.color;
            } else if let Some(c) = parse_color(v) {
                st.color = c;
            }
        }
        "background-color" => {
            if let Some(c) = parse_color_with_current(v, st.color) {
                st.background = c;
            }
        }
        "background-image" => {
            if vl == "none" {
                st.background_image = BackgroundImage::None;
            } else if let Some(img) = parse_background_image(v, st.color) {
                st.background_image = img;
            }
        }
        "background-size" => {
            if let Some(sz) = parse_bg_size(v, em, rem, vw, vh) {
                st.background_size = sz;
            }
        }
        "background-repeat" => {
            if let Some(rep) = parse_bg_repeat(&vl) {
                st.background_repeat = rep;
            }
        }
        "background-position" => {
            if let Some((px, py)) = parse_bg_position(v, em, rem, vw, vh) {
                st.bg_pos_x = px;
                st.bg_pos_y = py;
            }
        }
        "background-position-x" => {
            if let Some(px) = parse_bg_pos_axis(v, false, em, rem, vw, vh) {
                st.bg_pos_x = px;
            }
        }
        "background-position-y" => {
            if let Some(py) = parse_bg_pos_axis(v, true, em, rem, vw, vh) {
                st.bg_pos_y = py;
            }
        }
        "fill" => {
            if let Some(paint) = parse_svg_paint(v) {
                st.svg_fill = Some(paint);
            }
        }
        "stroke" => {
            if let Some(paint) = parse_svg_paint(v) {
                st.svg_stroke = Some(paint);
            }
        }
        "visibility" => {
            st.visibility = match vl.as_str() {
                "hidden" => Visibility::Hidden,
                "collapse" => Visibility::Collapse,
                _ => Visibility::Visible,
            };
        }
        "object-fit" => {
            st.object_fit = match vl.as_str() {
                "contain" => ObjectFit::Contain,
                "cover" => ObjectFit::Cover,
                "none" => ObjectFit::None,
                "scale-down" => ObjectFit::ScaleDown,
                _ => ObjectFit::Fill,
            };
        }
        "text-overflow" => {
            st.text_overflow_ellipsis = vl == "ellipsis";
        }
        "aspect-ratio" => {
            st.aspect_ratio = parse_aspect_ratio(&vl);
        }
        "background" => {
            if vl == "none" || vl == "transparent" {
                st.background = Color::TRANSPARENT;
                st.background_image = BackgroundImage::None;
                st.background_size = BgSize::Auto;
                st.bg_pos_x = BgPos::Pct(0.0);
                st.bg_pos_y = BgPos::Pct(0.0);
            } else {
                let mut found_color = None;
                let mut found_image = None;
                let mut found_repeat = None;
                let mut found_pos: Option<(BgPos, BgPos)> = None;
                let mut found_size: Option<BgSize> = None;
                for layer in split_top_level(v, ',') {
                    let toks = split_bg_tokens(layer);
                    let mut pos_toks: Vec<&str> = Vec::new();
                    let mut idx = 0usize;
                    while idx < toks.len() {
                        let tok = toks[idx];
                        if tok == "/" {
                            idx += 1;
                            let mut sz_toks: Vec<&str> = Vec::new();
                            while idx < toks.len() && sz_toks.len() < 2 {
                                let cand = toks[idx];
                                if is_bg_size_token(cand, em, rem, vw, vh) {
                                    sz_toks.push(cand);
                                    idx += 1;
                                    if cand.eq_ignore_ascii_case("cover") || cand.eq_ignore_ascii_case("contain") {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }
                            if found_size.is_none() && !sz_toks.is_empty() {
                                found_size = parse_bg_size_tokens(&sz_toks, em, rem, vw, vh);
                            }
                            continue;
                        }
                        let tl = tok.to_ascii_lowercase();
                        if matches!(tl.as_str(), "scroll" | "fixed" | "local" | "border-box" | "padding-box" | "content-box") {
                            idx += 1;
                            continue;
                        }
                        if found_image.is_none() {
                            if let Some(img) = parse_background_image_token(tok, st.color) {
                                found_image = Some(img);
                                idx += 1;
                                continue;
                            }
                        }
                        if found_repeat.is_none() {
                            if let Some(rep) = parse_bg_repeat(&tl) {
                                found_repeat = Some(rep);
                                idx += 1;
                                continue;
                            }
                        }
                        if found_color.is_none() {
                            if let Some(c) = parse_color_with_current(tok, st.color) {
                                found_color = Some(c);
                                idx += 1;
                                continue;
                            }
                        }
                        if found_pos.is_none() && is_bg_pos_token(tok, em, rem, vw, vh) {
                            pos_toks.push(tok);
                        }
                        idx += 1;
                    }
                    if found_pos.is_none() && !pos_toks.is_empty() {
                        found_pos = parse_bg_position_tokens(&pos_toks, em, rem, vw, vh);
                    }
                }
                if found_color.is_some() || found_image.is_some() {
                    st.background = found_color.unwrap_or(Color::TRANSPARENT);
                    st.background_image = found_image.unwrap_or(BackgroundImage::None);
                }
                if let Some(rep) = found_repeat {
                    st.background_repeat = rep;
                }
                if let Some((px, py)) = found_pos {
                    st.bg_pos_x = px;
                    st.bg_pos_y = py;
                }
                if let Some(sz) = found_size {
                    st.background_size = sz;
                }
            }
        }
        "box-shadow" => {
            if vl == "none" {
                st.box_shadows.clear();
            } else {
                let shadows = parse_box_shadows(v, st.color, em, rem, vw, vh);
                if !shadows.is_empty() {
                    st.box_shadows = shadows;
                }
            }
        }
        "content" => {
            st.content = parse_content(v);
        }
        "font" => {
            if let Some(pf) = parse_font_shorthand(v, em, rem, vw, vh) {
                st.font_italic = pf.italic;
                st.font_weight = pf.weight;
                st.font_bold = pf.weight >= 600;
                st.font_size = pf.size;
                st.line_height = pf.line_height;
                st.font_mono = pf.families.iter().any(|f| {
                    let fl = f.to_ascii_lowercase();
                    fl.contains("mono") || fl.contains("consolas") || fl.contains("courier")
                });
                st.font_family = pf.families;
            }
        }
        "font-size" => {
            if let Some(px) = parse_font_size_val(v, em, rem, vw, vh) {
                st.font_size = px;
            }
        }
        "font-weight" => {
            if let Some(w) = parse_font_weight(&vl) {
                st.font_weight = w;
                st.font_bold = w >= 600;
            }
        }
        "font-style" => st.font_italic = vl == "italic" || vl == "oblique",
        "font-family" => {
            let fams: Vec<String> = split_top_level(v, ',')
                .into_iter()
                .map(|s| unquote(s.trim()).to_string())
                .filter(|s| !s.is_empty())
                .collect();
            st.font_mono = fams.iter().any(|f| {
                let fl = f.to_ascii_lowercase();
                fl.contains("mono") || fl.contains("consolas") || fl.contains("courier")
            });
            st.font_family = fams;
        }
        "line-height" => {
            if let Some(mult) = vl.parse::<f32>().ok().filter(|v| v.is_finite()) {
                st.line_height = mult.clamp(0.8, 3.0);
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.line_height = (px / st.font_size.max(1.0)).clamp(0.8, 3.0);
            }
        }
        "text-align" => {
            st.text_align = match vl.as_str() {
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                _ => TextAlign::Left,
            };
        }
        "text-decoration" | "text-decoration-line" => {
            st.text_deco = if vl.contains("underline") {
                TextDeco::Underline
            } else if vl.contains("line-through") {
                TextDeco::LineThrough
            } else {
                TextDeco::None
            };
        }
        "white-space" => {
            st.white_space = match vl.as_str() {
                "pre" | "pre-wrap" => WhiteSpace::Pre,
                "nowrap" => WhiteSpace::NoWrap,
                _ => WhiteSpace::Normal,
            };
        }
        "margin" => {
            let (edges, auto_l, auto_r) = parse_shorthand_edges(v, em, rem, vw, vh);
            st.margin = edges;
            st.margin_auto_left = auto_l;
            st.margin_auto_right = auto_r;
            st.margin_auto_x = auto_l && auto_r;
        }
        "margin-top" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.top = px;
            }
        }
        "margin-right" => {
            if vl == "auto" {
                st.margin_auto_right = true;
                st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.right = px;
                st.margin_auto_right = false;
                st.margin_auto_x = false;
            }
        }
        "margin-bottom" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.bottom = px;
            }
        }
        "margin-left" => {
            if vl == "auto" {
                st.margin_auto_left = true;
                st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.left = px;
                st.margin_auto_left = false;
                st.margin_auto_x = false;
            }
        }
        "padding" => st.padding = parse_shorthand_edges(v, em, rem, vw, vh).0,
        "padding-top" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.padding.top = px.max(0.0);
            }
        }
        "padding-right" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.padding.right = px.max(0.0);
            }
        }
        "padding-bottom" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.padding.bottom = px.max(0.0);
            }
        }
        "padding-left" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.padding.left = px.max(0.0);
            }
        }
        "box-sizing" => st.box_sizing_border = vl == "border-box",
        "border" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width = Edges { top: w, right: w, bottom: w, left: w };
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors = [col; 4];
            }
        }
        "border-top" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.top = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[0] = col;
            }
        }
        "border-right" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.right = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[1] = col;
            }
        }
        "border-bottom" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.bottom = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[2] = col;
            }
        }
        "border-left" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.left = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[3] = col;
            }
        }
        "border-color" => {
            let cols: Vec<Color> = split_ws_top_level(v)
                .into_iter()
                .filter_map(|t| parse_color_with_current(t, st.color))
                .collect();
            match cols.as_slice() {
                [a] => {
                    st.border_colors = [*a; 4];
                    st.border_color = *a;
                }
                [tb, lr] => {
                    st.border_colors = [*tb, *lr, *tb, *lr];
                    st.border_color = *tb;
                }
                [t, lr, b] => {
                    st.border_colors = [*t, *lr, *b, *lr];
                    st.border_color = *t;
                }
                [t, r, b, l, ..] => {
                    st.border_colors = [*t, *r, *b, *l];
                    st.border_color = *t;
                }
                [] => {}
            }
        }
        "border-top-color" => {
            if let Some(c) = parse_color_with_current(v, st.color) {
                st.border_colors[0] = c;
                st.border_color = c;
            }
        }
        "border-right-color" => {
            if let Some(c) = parse_color_with_current(v, st.color) {
                st.border_colors[1] = c;
                st.border_color = c;
            }
        }
        "border-bottom-color" => {
            if let Some(c) = parse_color_with_current(v, st.color) {
                st.border_colors[2] = c;
                st.border_color = c;
            }
        }
        "border-left-color" => {
            if let Some(c) = parse_color_with_current(v, st.color) {
                st.border_colors[3] = c;
                st.border_color = c;
            }
        }
        "border-radius"
        | "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-left-radius"
        | "border-bottom-right-radius" => {
            let before_slash = v.split('/').next().unwrap_or(v);
            let first = split_ws_top_level(before_slash)
                .first()
                .copied()
                .unwrap_or(before_slash)
                .trim();
            if let Some(pct) = first.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()) {
                if pct.is_finite() {
                    st.border_radius_pct = Some(pct.max(0.0));
                    st.border_radius = 0.0;
                }
            } else if let Some(px) = parse_len(first, em, rem, vw, vh) {
                st.border_radius = px.max(0.0);
                st.border_radius_pct = None;
            }
        }
        "width" => set_size_and_calc(&mut st.width, &mut st.width_calc, v, em, rem, vw, vh),
        "max-width" => set_size_and_calc(&mut st.max_width, &mut st.max_width_calc, v, em, rem, vw, vh),
        "min-width" => set_size_and_calc(&mut st.min_width, &mut st.min_width_calc, v, em, rem, vw, vh),
        "height" => set_size_and_calc(&mut st.height, &mut st.height_calc, v, em, rem, vw, vh),
        "max-height" => set_size_and_calc(&mut st.max_height, &mut st.max_height_calc, v, em, rem, vw, vh),
        "min-height" => set_size_and_calc(&mut st.min_height, &mut st.min_height_calc, v, em, rem, vw, vh),
        "flex-direction" => {
            st.flex_dir = if vl.starts_with("column") {
                FlexDirection::Column
            } else {
                FlexDirection::Row
            };
        }
        "flex-wrap" => st.flex_wrap = vl.starts_with("wrap"),
        "flex-grow" => {
            if let Some(g) = vl.parse::<f32>().ok().filter(|v| v.is_finite()) {
                st.flex_grow = g.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Some(s) = vl.parse::<f32>().ok().filter(|v| v.is_finite()) {
                st.flex_shrink = s.max(0.0);
            }
        }
        "flex-basis" => {
            set_size_and_calc(&mut st.flex_basis, &mut st.flex_basis_calc, v, em, rem, vw, vh);
        }
        "order" => {
            if let Ok(ord) = vl.parse::<i32>() {
                st.order = ord;
            }
        }
        "flex" => apply_flex_shorthand(st, v, &vl, em, rem, vw, vh),
        "justify-content" => {
            st.justify = match vl.as_str() {
                "center" => JustifyContent::Center,
                "flex-end" | "end" | "right" => JustifyContent::End,
                "space-between" => JustifyContent::SpaceBetween,
                "space-around" | "space-evenly" => JustifyContent::SpaceAround,
                _ => JustifyContent::Start,
            };
        }
        "align-items" => st.align = parse_align(&vl),
        "justify-items" => st.justify_items = parse_align(&vl),
        "justify-self" => st.justify_self = if vl == "auto" { None } else { Some(parse_align(&vl)) },
        "align-self" => st.align_self = if vl == "auto" { None } else { Some(parse_align(&vl)) },
        "gap" => {
            let toks = split_ws_top_level(v);
            if let Some(r) = toks.first().and_then(|s| parse_len(s, em, rem, vw, vh)) {
                st.row_gap = r.max(0.0);
                st.col_gap = toks
                    .get(1)
                    .and_then(|s| parse_len(s, em, rem, vw, vh))
                    .unwrap_or(r)
                    .max(0.0);
            }
        }
        "column-gap" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.col_gap = px.max(0.0);
            }
        }
        "row-gap" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.row_gap = px.max(0.0);
            }
        }
        "grid-template-columns" => st.grid_template_cols = parse_grid_tracks(v, em, rem, vw, vh, 0),
        "grid-template-rows" => st.grid_template_rows = parse_grid_tracks(v, em, rem, vw, vh, 0),
        "grid-auto-rows" => {
            st.grid_auto_rows = parse_grid_tracks(v, em, rem, vw, vh, 0).into_iter().next();
        }
        "grid-column" => st.grid_col = parse_grid_placement(v),
        "grid-row" => st.grid_row = parse_grid_placement(v),
        "grid-column-start" => {
            let p = parse_grid_placement_part(v);
            st.grid_col.start = p.0;
            if p.1.is_some() {
                st.grid_col.span = p.1;
            }
        }
        "grid-column-end" => {
            let p = parse_grid_placement_part(v);
            st.grid_col.end = p.0;
            if p.1.is_some() {
                st.grid_col.span = p.1;
            }
        }
        "grid-row-start" => {
            let p = parse_grid_placement_part(v);
            st.grid_row.start = p.0;
            if p.1.is_some() {
                st.grid_row.span = p.1;
            }
        }
        "grid-row-end" => {
            let p = parse_grid_placement_part(v);
            st.grid_row.end = p.0;
            if p.1.is_some() {
                st.grid_row.span = p.1;
            }
        }
        "cursor" => {
            st.cursor = match vl.as_str() {
                "pointer" => CursorKind::Pointer,
                "text" => CursorKind::Text,
                "not-allowed" => CursorKind::NotAllowed,
                _ => CursorKind::Default,
            };
        }
        "opacity" => {
            if let Some(o) = vl.parse::<f32>().ok().filter(|v| v.is_finite()) {
                st.opacity = o.clamp(0.0, 1.0);
            }
        }
        "transform" => st.transform = parse_transform(v, em, rem, vw, vh),
        "transform-origin" => st.transform_origin = parse_transform_origin(v, em, rem, vw, vh),
        _ => {}
    }
}

fn parse_align(vl: &str) -> AlignItems {
    match vl {
        "center" => AlignItems::Center,
        "flex-start" | "start" => AlignItems::Start,
        "flex-end" | "end" => AlignItems::End,
        _ => AlignItems::Stretch,
    }
}

fn parse_bg_repeat(vl: &str) -> Option<BgRepeat> {
    match vl {
        "no-repeat" => Some(BgRepeat::NoRepeat),
        "repeat-x" => Some(BgRepeat::RepeatX),
        "repeat-y" => Some(BgRepeat::RepeatY),
        "repeat" => Some(BgRepeat::Repeat),
        _ => None,
    }
}

fn parse_svg_paint(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() {
        return None;
    }
    let tl = t.to_ascii_lowercase();
    if tl == "none" {
        return Some("none".to_string());
    }
    if tl == "currentcolor" {
        return Some("currentColor".to_string());
    }
    if tl.starts_with("url(") {
        return Some(t.to_string());
    }
    if let Some(c) = parse_color(t) {
        if c.a == 0 {
            return Some("none".to_string());
        }
        if c.a == 255 {
            return Some(c.to_hex());
        }
        return Some(format!("rgba({},{},{},{:.3})", c.r, c.g, c.b, c.a as f32 / 255.0));
    }
    None
}

fn parse_bg_size_dim(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<SizeVal> {
    let tl = tok.trim().to_ascii_lowercase();
    if tl == "auto" {
        return Some(SizeVal::Auto);
    }
    if let Some(p) = tl.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()) {
        if p.is_finite() {
            return Some(SizeVal::Pct(p.max(0.0)));
        }
    }
    parse_len(&tl, em, rem, vw, vh).map(|px| SizeVal::Px(px.max(0.0)))
}

fn is_bg_size_token(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> bool {
    let tl = tok.trim().to_ascii_lowercase();
    matches!(tl.as_str(), "cover" | "contain" | "auto")
        || parse_bg_size_dim(tok, em, rem, vw, vh).is_some()
}

fn parse_bg_size_tokens(toks: &[&str], em: f32, rem: f32, vw: f32, vh: f32) -> Option<BgSize> {
    match toks {
        [] => None,
        [a] => {
            let tl = a.trim().to_ascii_lowercase();
            match tl.as_str() {
                "cover" => Some(BgSize::Cover),
                "contain" => Some(BgSize::Contain),
                "auto" => Some(BgSize::Auto),
                _ => parse_bg_size_dim(a, em, rem, vw, vh).map(|w| BgSize::Dims(w, SizeVal::Auto)),
            }
        }
        [a, b, ..] => {
            let sw = parse_bg_size_dim(a, em, rem, vw, vh)?;
            let sh = parse_bg_size_dim(b, em, rem, vw, vh)?;
            if matches!(sw, SizeVal::Auto) && matches!(sh, SizeVal::Auto) {
                Some(BgSize::Auto)
            } else {
                Some(BgSize::Dims(sw, sh))
            }
        }
    }
}

fn parse_bg_size(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<BgSize> {
    let layer = split_top_level(v, ',').into_iter().next().unwrap_or(v);
    let toks = split_ws_top_level(layer);
    parse_bg_size_tokens(&toks, em, rem, vw, vh)
}

fn parse_bg_pos_axis(tok: &str, vertical: bool, em: f32, rem: f32, vw: f32, vh: f32) -> Option<BgPos> {
    let tl = tok.trim().to_ascii_lowercase();
    if !vertical {
        match tl.as_str() {
            "left" => return Some(BgPos::Pct(0.0)),
            "center" => return Some(BgPos::Pct(50.0)),
            "right" => return Some(BgPos::Pct(100.0)),
            _ => {}
        }
    } else {
        match tl.as_str() {
            "top" => return Some(BgPos::Pct(0.0)),
            "center" => return Some(BgPos::Pct(50.0)),
            "bottom" => return Some(BgPos::Pct(100.0)),
            _ => {}
        }
    }
    if let Some(p) = tl.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()) {
        if p.is_finite() {
            return Some(BgPos::Pct(p));
        }
    }
    parse_len(&tl, em, rem, vw, vh).map(BgPos::Px)
}

fn is_bg_pos_token(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> bool {
    let tl = tok.trim().to_ascii_lowercase();
    matches!(tl.as_str(), "left" | "right" | "top" | "bottom" | "center")
        || tl
            .strip_suffix('%')
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|p| p.is_finite())
            .is_some()
        || parse_len(&tl, em, rem, vw, vh).is_some()
}

fn parse_bg_position_tokens(toks: &[&str], em: f32, rem: f32, vw: f32, vh: f32) -> Option<(BgPos, BgPos)> {
    match toks {
        [] => None,
        [a] => {
            let al = a.trim().to_ascii_lowercase();
            match al.as_str() {
                "top" => Some((BgPos::Pct(50.0), BgPos::Pct(0.0))),
                "bottom" => Some((BgPos::Pct(50.0), BgPos::Pct(100.0))),
                "left" => Some((BgPos::Pct(0.0), BgPos::Pct(50.0))),
                "right" => Some((BgPos::Pct(100.0), BgPos::Pct(50.0))),
                "center" => Some((BgPos::Pct(50.0), BgPos::Pct(50.0))),
                _ => parse_bg_pos_axis(a, false, em, rem, vw, vh).map(|x| (x, BgPos::Pct(50.0))),
            }
        }
        [a, b] => {
            let al = a.trim().to_ascii_lowercase();
            let bl = b.trim().to_ascii_lowercase();
            let a_vert = matches!(al.as_str(), "top" | "bottom");
            let b_horiz = matches!(bl.as_str(), "left" | "right");
            if (a_vert && (b_horiz || bl == "center")) || (al == "center" && b_horiz) {
                let x = parse_bg_pos_axis(b, false, em, rem, vw, vh)?;
                let y = parse_bg_pos_axis(a, true, em, rem, vw, vh)?;
                Some((x, y))
            } else {
                let x = parse_bg_pos_axis(a, false, em, rem, vw, vh)?;
                let y = parse_bg_pos_axis(b, true, em, rem, vw, vh)?;
                Some((x, y))
            }
        }
        _ => {
            let mut ox: Option<BgPos> = None;
            let mut oy: Option<BgPos> = None;
            let mut i = 0usize;
            while i < toks.len() {
                let kw = toks[i].trim().to_ascii_lowercase();
                let next_off = toks.get(i + 1).and_then(|t| {
                    let tl = t.trim().to_ascii_lowercase();
                    if matches!(tl.as_str(), "left" | "right" | "top" | "bottom" | "center") {
                        None
                    } else {
                        parse_bg_pos_axis(t, false, em, rem, vw, vh)
                    }
                });
                match kw.as_str() {
                    "left" => {
                        ox = Some(next_off.unwrap_or(BgPos::Pct(0.0)));
                        i += if next_off.is_some() { 2 } else { 1 };
                    }
                    "right" => {
                        ox = Some(match next_off {
                            Some(BgPos::Pct(p)) => BgPos::Pct(100.0 - p),
                            _ => BgPos::Pct(100.0),
                        });
                        i += if next_off.is_some() { 2 } else { 1 };
                    }
                    "top" => {
                        oy = Some(next_off.unwrap_or(BgPos::Pct(0.0)));
                        i += if next_off.is_some() { 2 } else { 1 };
                    }
                    "bottom" => {
                        oy = Some(match next_off {
                            Some(BgPos::Pct(p)) => BgPos::Pct(100.0 - p),
                            _ => BgPos::Pct(100.0),
                        });
                        i += if next_off.is_some() { 2 } else { 1 };
                    }
                    "center" => {
                        if ox.is_none() {
                            ox = Some(BgPos::Pct(50.0));
                        } else if oy.is_none() {
                            oy = Some(BgPos::Pct(50.0));
                        }
                        i += 1;
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            if ox.is_some() || oy.is_some() {
                Some((ox.unwrap_or(BgPos::Pct(50.0)), oy.unwrap_or(BgPos::Pct(50.0))))
            } else {
                None
            }
        }
    }
}

fn parse_bg_position(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<(BgPos, BgPos)> {
    let layer = split_top_level(v, ',').into_iter().next().unwrap_or(v);
    let toks = split_ws_top_level(layer);
    parse_bg_position_tokens(&toks, em, rem, vw, vh)
}

fn split_bg_tokens(layer: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for raw in split_ws_top_level(layer) {
        let b = raw.as_bytes();
        let mut start = 0usize;
        let mut parens = 0i32;
        let mut quote: Option<u8> = None;
        let mut i = 0usize;
        while i < b.len() {
            if b[i] == b'\\' {
                i = (i + 2).min(b.len());
                continue;
            }
            if let Some(q) = quote {
                if b[i] == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b[i] {
                b'"' | b'\'' => quote = Some(b[i]),
                b'(' => parens += 1,
                b')' => parens = (parens - 1).max(0),
                b'/' if parens == 0 => {
                    if i > start {
                        out.push(&raw[start..i]);
                    }
                    out.push("/");
                    start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        if start < raw.len() {
            out.push(&raw[start..]);
        }
    }
    out
}

fn parse_aspect_ratio(vl: &str) -> Option<f32> {
    if vl == "auto" {
        return None;
    }
    if let Some((a, b)) = vl.split_once('/') {
        let num = a.trim().parse::<f32>().ok()?;
        let den = b.trim().parse::<f32>().ok()?;
        if num.is_finite() && den.is_finite() && num > 0.0 && den > 0.0 {
            let r = num / den;
            return r.is_finite().then_some(r);
        }
        return None;
    }
    let ratio = vl.parse::<f32>().ok()?;
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
}

fn parse_overflow(vl: &str) -> Overflow {
    match vl {
        "hidden" | "clip" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" => Overflow::Auto,
        _ => Overflow::Visible,
    }
}

fn parse_grid_tracks(v: &str, em: f32, rem: f32, vw: f32, vh: f32, depth: usize) -> Vec<GridTrack> {
    let mut out = Vec::new();
    parse_grid_tracks_into(v, em, rem, vw, vh, depth, &mut out);
    out
}

fn parse_grid_tracks_into(
    v: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
    depth: usize,
    out: &mut Vec<GridTrack>,
) {
    if depth >= MAX_CSS_DEPTH || out.len() >= MAX_GRID_TRACKS {
        return;
    }
    let vl = v.trim();
    if vl.eq_ignore_ascii_case("none") {
        return;
    }
    for tok in split_ws_top_level(vl) {
        if out.len() >= MAX_GRID_TRACKS {
            break;
        }
        let tl = tok.to_ascii_lowercase();
        if let Some(inner) = tl.strip_prefix("repeat(").and_then(|r| r.strip_suffix(')')) {
            let parts = split_top_level(inner, ',');
            if parts.len() == 2 {
                let count_s = parts[0].trim();
                if count_s == "auto-fill" || count_s == "auto-fit" {
                    let mut sub = Vec::new();
                    parse_grid_tracks_into(parts[1].trim(), em, rem, vw, vh, depth + 1, &mut sub);
                    if let Some(first) = sub.into_iter().next() {
                        if count_s == "auto-fill" {
                            out.push(GridTrack::AutoFill(Box::new(first)));
                        } else {
                            out.push(GridTrack::AutoFit(Box::new(first)));
                        }
                    }
                } else if let Ok(n) = count_s.parse::<usize>() {
                    let reps = n.min(64);
                    if reps > 0 {
                        let start = out.len();
                        parse_grid_tracks_into(parts[1].trim(), em, rem, vw, vh, depth + 1, out);
                        let unit_len = out.len() - start;
                        if unit_len > 0 {
                            for _ in 1..reps {
                                if out.len() >= MAX_GRID_TRACKS {
                                    break;
                                }
                                let take = unit_len.min(MAX_GRID_TRACKS - out.len());
                                for idx in start..start + take {
                                    let item = out[idx].clone();
                                    out.push(item);
                                }
                            }
                        }
                    }
                }
            }
        } else if let Some(inner) = tl.strip_prefix("minmax(").and_then(|r| r.strip_suffix(')')) {
            let parts = split_top_level(inner, ',');
            if parts.len() == 2 {
                let lo = parse_single_track(parts[0].trim(), em, rem, vw, vh);
                let hi = parse_single_track(parts[1].trim(), em, rem, vw, vh);
                out.push(GridTrack::MinMax(Box::new(lo), Box::new(hi)));
            }
        } else {
            out.push(parse_single_track(&tl, em, rem, vw, vh));
        }
    }
}

fn parse_single_track(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> GridTrack {
    if let Some(n) = tok
        .strip_suffix("fr")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
    {
        return GridTrack::Fr(n.max(0.0));
    }
    if let Some(p) = tok
        .strip_suffix('%')
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
    {
        return GridTrack::Pct(p.max(0.0));
    }
    if let Some(px) = parse_len(tok, em, rem, vw, vh) {
        return GridTrack::Px(px.max(0.0));
    }
    GridTrack::Auto
}

fn parse_grid_placement(v: &str) -> GridPlacement {
    let parts: Vec<&str> = v.split('/').map(str::trim).collect();
    let mut gp = GridPlacement::default();
    if let Some(p0) = parts.first() {
        let (line, span) = parse_grid_placement_part(p0);
        gp.start = line;
        gp.span = span;
    }
    if let Some(p1) = parts.get(1) {
        let (line, span) = parse_grid_placement_part(p1);
        if let Some(s) = span {
            gp.span = Some(s);
        } else if let Some(l) = line {
            gp.end = Some(l);
        }
    }
    gp
}

fn parse_grid_placement_part(s: &str) -> (Option<i32>, Option<u32>) {
    let low = s.trim().to_ascii_lowercase();
    if low == "auto" {
        return (None, None);
    }
    if let Some(rest) = low.strip_prefix("span") {
        let n = rest.trim().parse::<u32>().ok().map(|v| v.max(1));
        return (None, n);
    }
    (low.parse::<i32>().ok(), None)
}

fn parse_transform(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Vec<TransformOp> {
    let vl = v.trim();
    if vl.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    let mut ops = Vec::new();
    let mut rest = vl;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let Some(open) = rest.find('(') else { break };
        let name = rest[..open].trim().to_ascii_lowercase();
        let after = &rest[open + 1..];
        let Some(close) = find_matching_paren(after) else { break };
        let inner = &after[..close];
        rest = &after[close + 1..];
        let args: Vec<&str> = split_top_level(inner, ',').into_iter().map(str::trim).collect();
        match name.as_str() {
            "translate" => {
                let x = args.first().map_or(SizeVal::Px(0.0), |a| parse_size(a, em, rem, vw, vh));
                let y = args.get(1).map_or(SizeVal::Px(0.0), |a| parse_size(a, em, rem, vw, vh));
                ops.push(TransformOp::Translate(x, y));
            }
            "translatex" => {
                let x = args.first().map_or(SizeVal::Px(0.0), |a| parse_size(a, em, rem, vw, vh));
                ops.push(TransformOp::Translate(x, SizeVal::Px(0.0)));
            }
            "translatey" => {
                let y = args.first().map_or(SizeVal::Px(0.0), |a| parse_size(a, em, rem, vw, vh));
                ops.push(TransformOp::Translate(SizeVal::Px(0.0), y));
            }
            "scale" => {
                let sx = args
                    .first()
                    .and_then(|a| a.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0);
                let sy = args
                    .get(1)
                    .and_then(|a| a.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(sx);
                ops.push(TransformOp::Scale(sx, sy));
            }
            "scalex" => {
                let sx = args
                    .first()
                    .and_then(|a| a.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0);
                ops.push(TransformOp::Scale(sx, 1.0));
            }
            "scaley" => {
                let sy = args
                    .first()
                    .and_then(|a| a.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0);
                ops.push(TransformOp::Scale(1.0, sy));
            }
            "rotate" => {
                if let Some(rad) = args.first().and_then(|a| parse_angle(a)) {
                    ops.push(TransformOp::Rotate(rad));
                }
            }
            "skew" => {
                let ax = args.first().and_then(|a| parse_angle(a)).unwrap_or(0.0);
                let ay = args.get(1).and_then(|a| parse_angle(a)).unwrap_or(0.0);
                ops.push(TransformOp::Skew(ax, ay));
            }
            "skewx" => {
                let ax = args.first().and_then(|a| parse_angle(a)).unwrap_or(0.0);
                ops.push(TransformOp::Skew(ax, 0.0));
            }
            "skewy" => {
                let ay = args.first().and_then(|a| parse_angle(a)).unwrap_or(0.0);
                ops.push(TransformOp::Skew(0.0, ay));
            }
            "matrix" if args.len() == 6 => {
                let mut m = [0.0f32; 6];
                let mut ok = true;
                for (i, a) in args.iter().enumerate() {
                    if let Some(n) = a.parse::<f32>().ok().filter(|v| v.is_finite()) {
                        m[i] = n;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    ops.push(TransformOp::Matrix(m));
                }
            }
            _ => {}
        }
    }
    ops
}

fn parse_angle(s: &str) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    if t == "0" {
        return Some(0.0);
    }
    let rad = if let Some(n) = t.strip_suffix("deg") {
        n.trim().parse::<f32>().ok().map(|d| d.to_radians())
    } else if let Some(n) = t.strip_suffix("rad") {
        n.trim().parse::<f32>().ok()
    } else if let Some(n) = t.strip_suffix("turn") {
        n.trim().parse::<f32>().ok().map(|u| u * std::f32::consts::TAU)
    } else if let Some(n) = t.strip_suffix("grad") {
        n.trim().parse::<f32>().ok().map(|g| g * std::f32::consts::PI / 200.0)
    } else {
        None
    };
    rad.filter(|v| v.is_finite())
}

fn parse_transform_origin(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> (SizeVal, SizeVal) {
    let toks: Vec<&str> = v.split_whitespace().collect();
    let parse_one = |t: &str| -> SizeVal {
        match t.to_ascii_lowercase().as_str() {
            "left" | "top" => SizeVal::Pct(0.0),
            "center" => SizeVal::Pct(50.0),
            "right" | "bottom" => SizeVal::Pct(100.0),
            _ => parse_size(t, em, rem, vw, vh),
        }
    };
    let ox = toks.first().map_or(SizeVal::Pct(50.0), |s| parse_one(s));
    let oy = toks.get(1).map_or(SizeVal::Pct(50.0), |s| parse_one(s));
    (ox, oy)
}

fn parse_border(v: &str, current: Color, em: f32, rem: f32, vw: f32, vh: f32) -> (f32, Option<Color>) {
    let trimmed = v.trim();
    if trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("hidden")
        || trimmed == "0"
    {
        return (0.0, None);
    }
    let mut width: Option<f32> = None;
    let mut has_style = false;
    let mut has_none = false;
    let mut color = None;
    for tok in split_ws_top_level(trimmed) {
        let tl = tok.to_ascii_lowercase();
        match tl.as_str() {
            "none" | "hidden" => has_none = true,
            "thin" => width = Some(1.0),
            "medium" => width = Some(3.0),
            "thick" => width = Some(5.0),
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => {
                has_style = true;
            }
            _ => {
                if let Some(px) = parse_len(tok, em, rem, vw, vh) {
                    width = Some(px.max(0.0));
                } else if let Some(c) = parse_color_with_current(tok, current) {
                    color = Some(c);
                }
            }
        }
    }
    let w = if has_none {
        0.0
    } else {
        width.unwrap_or(if has_style { 3.0 } else { 0.0 })
    };
    (w, color)
}

fn parse_shorthand_edges(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> (Edges, bool, bool) {
    let toks = split_ws_top_level(v);
    let val = |idx: usize| -> f32 {
        let t = toks[idx];
        if t.eq_ignore_ascii_case("auto") {
            0.0
        } else {
            parse_len(t, em, rem, vw, vh).unwrap_or(0.0)
        }
    };
    let (auto_l, auto_r) = match toks.len() {
        1 => {
            let a = toks[0].eq_ignore_ascii_case("auto");
            (a, a)
        }
        2 | 3 => {
            let a = toks[1].eq_ignore_ascii_case("auto");
            (a, a)
        }
        4 => (
            toks[3].eq_ignore_ascii_case("auto"),
            toks[1].eq_ignore_ascii_case("auto"),
        ),
        _ => (false, false),
    };
    let edges = match toks.len() {
        1 => {
            let a = val(0);
            Edges { top: a, right: a, bottom: a, left: a }
        }
        2 => {
            let (tb, lr) = (val(0), val(1));
            Edges { top: tb, right: lr, bottom: tb, left: lr }
        }
        3 => Edges { top: val(0), right: val(1), bottom: val(2), left: val(1) },
        4 => Edges { top: val(0), right: val(1), bottom: val(2), left: val(3) },
        _ => Edges::default(),
    };
    (edges, auto_l, auto_r)
}

fn apply_flex_shorthand(
    st: &mut ComputedStyle,
    v: &str,
    vl: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) {
    match vl {
        "none" => {
            st.flex_grow = 0.0;
            st.flex_shrink = 0.0;
            st.flex_basis = SizeVal::Auto;
            st.flex_basis_calc = None;
            return;
        }
        "auto" => {
            st.flex_grow = 1.0;
            st.flex_shrink = 1.0;
            st.flex_basis = SizeVal::Auto;
            st.flex_basis_calc = None;
            return;
        }
        _ => {}
    }
    let toks = split_ws_top_level(v);
    if toks.is_empty() {
        return;
    }
    let mut nums: Vec<f32> = Vec::new();
    let mut basis_tok: Option<&str> = None;
    for tok in toks {
        let tl = tok.to_ascii_lowercase();
        if let Ok(n) = tl.parse::<f32>() {
            if !n.is_finite() {
                return;
            }
            if nums.len() < 2 {
                nums.push(n.max(0.0));
            } else if n == 0.0 && basis_tok.is_none() {
                basis_tok = Some(tok);
            } else {
                return;
            }
        } else if basis_tok.is_none() {
            basis_tok = Some(tok);
        } else {
            return;
        }
    }
    if nums.is_empty() && basis_tok.is_none() {
        return;
    }
    st.flex_grow = nums.first().copied().unwrap_or(1.0);
    st.flex_shrink = nums.get(1).copied().unwrap_or(1.0);
    if let Some(bt) = basis_tok {
        if bt.eq_ignore_ascii_case("content") {
            st.flex_basis = SizeVal::Auto;
            st.flex_basis_calc = None;
        } else {
            set_size_and_calc(&mut st.flex_basis, &mut st.flex_basis_calc, bt, em, rem, vw, vh);
        }
    } else {
        st.flex_basis = SizeVal::Px(0.0);
        st.flex_basis_calc = None;
    }
}

struct ParsedFontShorthand {
    italic: bool,
    weight: u16,
    size: f32,
    line_height: f32,
    families: Vec<String>,
}

fn parse_font_size_val(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<f32> {
    let t = v.trim();
    if let Some(px) = parse_len(t, em, rem, vw, vh) {
        return Some(px.clamp(8.0, 96.0));
    }
    if let Some(p) = t.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite()) {
        return Some((em * p / 100.0).clamp(8.0, 96.0));
    }
    match t.to_ascii_lowercase().as_str() {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "smaller" => Some((em * 0.833).clamp(8.0, 96.0)),
        "larger" => Some((em * 1.2).clamp(8.0, 96.0)),
        _ => None,
    }
}

fn parse_line_height_val(v: &str, fs: f32, rem: f32, vw: f32, vh: f32) -> Option<f32> {
    let t = v.trim();
    let tl = t.to_ascii_lowercase();
    if tl == "normal" {
        return Some(1.4);
    }
    if let Ok(mult) = tl.parse::<f32>() {
        if mult.is_finite() {
            return Some(mult.clamp(0.8, 3.0));
        }
    }
    if let Some(p) = t.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite()) {
        return Some((p / 100.0).clamp(0.8, 3.0));
    }
    parse_len(t, fs, rem, vw, vh).map(|px| (px / fs.max(1.0)).clamp(0.8, 3.0))
}

fn split_ws_top_level_spans(src: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let b = src.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let start = i;
        let mut parens = 0i32;
        let mut quote: Option<u8> = None;
        while i < b.len() {
            if let Some(q) = quote {
                if b[i] == q && (i == 0 || b[i - 1] != b'\\') {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b[i] {
                b'"' | b'\'' => quote = Some(b[i]),
                b'(' => parens += 1,
                b')' => parens = (parens - 1).max(0),
                c if c.is_ascii_whitespace() && parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        out.push((start, i));
    }
    out
}

fn parse_font_shorthand(
    v: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) -> Option<ParsedFontShorthand> {
    let spans = split_ws_top_level_spans(v);
    if spans.len() < 2 {
        return None;
    }
    let mut italic = false;
    let mut weight = 400u16;
    let mut size_opt = None;
    let mut line_height = 1.4f32;
    let mut fam_start = None;
    for (idx, &(s, e)) in spans.iter().enumerate() {
        let tok = &v[s..e];
        let (sz_raw, lh_inline) = match tok.split_once('/') {
            Some((a, b)) => (a, Some(b)),
            None => (tok, None),
        };
        if let Some(sz) = parse_font_size_val(sz_raw, em, rem, vw, vh) {
            size_opt = Some(sz);
            let fam_idx = if let Some(lh_part) = lh_inline {
                if !lh_part.is_empty() {
                    if let Some(lh) = parse_line_height_val(lh_part, sz, rem, vw, vh) {
                        line_height = lh;
                    }
                    idx + 1
                } else if let Some(&(ns, ne)) = spans.get(idx + 1) {
                    if let Some(lh) = parse_line_height_val(&v[ns..ne], sz, rem, vw, vh) {
                        line_height = lh;
                    }
                    idx + 2
                } else {
                    idx + 1
                }
            } else if let Some(&(ns, ne)) = spans.get(idx + 1) {
                let next = &v[ns..ne];
                if next == "/" {
                    if let Some(&(ls, le)) = spans.get(idx + 2) {
                        if let Some(lh) = parse_line_height_val(&v[ls..le], sz, rem, vw, vh) {
                            line_height = lh;
                        }
                    }
                    idx + 3
                } else if let Some(rest) = next.strip_prefix('/') {
                    if let Some(lh) = parse_line_height_val(rest, sz, rem, vw, vh) {
                        line_height = lh;
                    }
                    idx + 2
                } else {
                    idx + 1
                }
            } else {
                idx + 1
            };
            fam_start = spans.get(fam_idx).map(|(fs, _)| *fs);
            break;
        }
        let tl = tok.to_ascii_lowercase();
        if matches!(tl.as_str(), "italic" | "oblique") {
            italic = true;
        } else if let Some(w) = parse_font_weight(&tl) {
            weight = w;
        }
    }
    let size = size_opt?;
    let fam_slice = v[fam_start?..].trim();
    let families: Vec<String> = split_top_level(fam_slice, ',')
        .into_iter()
        .map(|s| unquote(s.trim()).to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if families.is_empty() {
        return None;
    }
    Some(ParsedFontShorthand {
        italic,
        weight,
        size,
        line_height,
        families,
    })
}

fn parse_background_image(v: &str, current: Color) -> Option<BackgroundImage> {
    for layer in split_top_level(v, ',') {
        for tok in split_ws_top_level(layer) {
            if let Some(img) = parse_background_image_token(tok, current) {
                return Some(img);
            }
        }
    }
    None
}

fn strip_css_fn<'a>(tok: &'a str, name: &str) -> Option<&'a str> {
    let after = strip_prefix_ascii_ci(tok.trim(), name)?;
    let close = find_matching_paren(after)?;
    (close + 1 == after.len()).then_some(&after[..close])
}

fn parse_background_image_token(tok: &str, current: Color) -> Option<BackgroundImage> {
    if let Some(inner) = strip_css_fn(tok, "linear-gradient(") {
        let args: Vec<&str> = split_top_level(inner, ',').into_iter().map(str::trim).collect();
        if args.is_empty() {
            return None;
        }
        let mut angle_deg = 180.0;
        let mut start = 0usize;
        if let Some(a) = parse_gradient_angle_or_dir(args[0]) {
            angle_deg = a;
            start = 1;
        }
        let stops = parse_gradient_stops(&args[start..], current);
        return (!stops.is_empty()).then_some(BackgroundImage::LinearGradient { angle_deg, stops });
    }
    if let Some(inner) = strip_css_fn(tok, "radial-gradient(") {
        let args: Vec<&str> = split_top_level(inner, ',').into_iter().map(str::trim).collect();
        if args.is_empty() {
            return None;
        }
        let first_tok = split_ws_top_level(args[0]).into_iter().next().unwrap_or("");
        let start = if parse_color_with_current(first_tok, current).is_none() { 1 } else { 0 };
        let stops = parse_gradient_stops(&args[start..], current);
        return (!stops.is_empty()).then_some(BackgroundImage::RadialGradient { stops });
    }
    if let Some(inner) = strip_css_fn(tok, "url(") {
        let url = unquote(inner.trim()).trim().to_string();
        return (!url.is_empty()).then_some(BackgroundImage::Url(url));
    }
    None
}

fn parse_gradient_angle_or_dir(arg: &str) -> Option<f32> {
    let low = arg.trim().to_ascii_lowercase();
    if let Some(dir) = low.strip_prefix("to ") {
        let mut has_top = false;
        let mut has_bottom = false;
        let mut has_left = false;
        let mut has_right = false;
        for word in dir.split_whitespace() {
            match word {
                "top" => has_top = true,
                "bottom" => has_bottom = true,
                "left" => has_left = true,
                "right" => has_right = true,
                _ => return None,
            }
        }
        return match (has_top, has_bottom, has_left, has_right) {
            (true, false, false, false) => Some(0.0),
            (false, false, false, true) => Some(90.0),
            (false, true, false, false) => Some(180.0),
            (false, false, true, false) => Some(270.0),
            (true, false, false, true) => Some(45.0),
            (false, true, false, true) => Some(135.0),
            (false, true, true, false) => Some(225.0),
            (true, false, true, false) => Some(315.0),
            _ => None,
        };
    }
    if low.ends_with("deg") || low.ends_with("rad") || low.ends_with("turn") || low.ends_with("grad")
    {
        return parse_angle(&low).map(|r| r.to_degrees()).filter(|v| v.is_finite());
    }
    None
}

fn parse_gradient_stops(args: &[&str], current: Color) -> Vec<GradientStop> {
    let mut stops = Vec::with_capacity(args.len());
    for arg in args {
        let toks = split_ws_top_level(arg);
        let Some(first) = toks.first() else { continue };
        let Some(color) = parse_color_with_current(first, current) else { continue };
        let pos = toks
            .get(1)
            .and_then(|p| p.strip_suffix('%'))
            .and_then(|n| n.trim().parse::<f32>().ok())
            .filter(|p| p.is_finite())
            .map(|p| (p / 100.0).clamp(0.0, 1.0));
        stops.push(GradientStop { color, pos });
    }
    stops
}

fn parse_box_shadows(v: &str, current: Color, em: f32, rem: f32, vw: f32, vh: f32) -> Vec<BoxShadow> {
    let mut out = Vec::new();
    for part in split_top_level(v, ',') {
        let mut inset = false;
        let mut lengths = Vec::new();
        let mut color = None;
        for tok in split_ws_top_level(part) {
            if tok.eq_ignore_ascii_case("inset") {
                inset = true;
            } else if let Some(px) = parse_len(tok, em, rem, vw, vh) {
                lengths.push(px);
            } else if let Some(c) = parse_color_with_current(tok, current) {
                color = Some(c);
            }
        }
        if lengths.len() >= 2 {
            out.push(BoxShadow {
                offset_x: lengths[0],
                offset_y: lengths[1],
                blur: lengths.get(2).copied().unwrap_or(0.0).max(0.0),
                spread: lengths.get(3).copied().unwrap_or(0.0),
                color: color.unwrap_or(current),
                inset,
            });
        }
    }
    out
}

fn parse_content(v: &str) -> Option<String> {
    let t = v.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("normal") {
        return None;
    }
    let b = t.as_bytes();
    if b.len() >= 2 && ((b[0] == b'"' && b[b.len() - 1] == b'"') || (b[0] == b'\'' && b[b.len() - 1] == b'\'')) {
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.peek().copied() {
                Some('n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('t') => {
                    chars.next();
                    out.push('\t');
                }
                Some(esc) if esc.is_ascii_hexdigit() => {
                    let mut hex = String::new();
                    for _ in 0..6 {
                        if let Some(&h) = chars.peek() {
                            if h.is_ascii_hexdigit() {
                                hex.push(h);
                                chars.next();
                            } else {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    if matches!(chars.peek(), Some(' ')) {
                        chars.next();
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(decoded) = char::from_u32(code) {
                            out.push(decoded);
                        }
                    }
                }
                Some(other) => {
                    chars.next();
                    out.push(other);
                }
                None => {}
            }
        }
        return Some(out);
    }
    None
}

fn parse_size_and_calc(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> (SizeVal, Option<CalcExpr>) {
    let vl = v.trim().to_ascii_lowercase();
    if vl == "auto" || vl == "none" {
        return (SizeVal::Auto, None);
    }
    if let Some(p) = vl.strip_suffix('%').and_then(|s| s.parse::<f32>().ok()).filter(|v| v.is_finite()) {
        return (SizeVal::Pct(p), None);
    }
    if let Some(expr) = parse_calc_expr(&vl, em, rem, vw, vh) {
        if !expr.has_pct() {
            return (SizeVal::Px(expr.eval(0.0)), None);
        }
        if let CalcExpr::Pct(p) = expr {
            return (SizeVal::Pct(p), None);
        }
        return (SizeVal::Auto, Some(expr));
    }
    (parse_len(&vl, em, rem, vw, vh).map_or(SizeVal::Auto, SizeVal::Px), None)
}

fn set_size_and_calc(
    slot: &mut SizeVal,
    calc_slot: &mut Option<CalcExpr>,
    v: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) {
    let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
    *slot = sz;
    *calc_slot = calc;
}

fn parse_size(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> SizeVal {
    parse_size_and_calc(v, em, rem, vw, vh).0
}

struct ParsedCalc {
    expr: CalcExpr,
    scalar: Option<f32>,
}

struct CalcParser<'a> {
    s: &'a str,
    pos: usize,
    depth: usize,
    nodes: usize,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
}

impl<'a> CalcParser<'a> {
    fn take_node(&mut self) -> Option<()> {
        if self.nodes >= MAX_CALC_NODES {
            return None;
        }
        self.nodes += 1;
        Some(())
    }

    fn maybe_negate(&mut self, p: ParsedCalc, sign: f32) -> Option<ParsedCalc> {
        if sign < 0.0 {
            self.take_node()?;
            Some(ParsedCalc {
                expr: CalcExpr::Mul(Box::new(p.expr), -1.0),
                scalar: p.scalar.map(|v| -v),
            })
        } else {
            Some(p)
        }
    }

    fn skip_ws(&mut self) {
        let b = self.s.as_bytes();
        while self.pos < b.len() && b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_arg_list(&mut self) -> Option<Vec<CalcExpr>> {
        let mut args = Vec::new();
        loop {
            let item = self.parse_expr()?;
            args.push(item.expr);
            self.skip_ws();
            match self.s.as_bytes().get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b')') => {
                    self.pos += 1;
                    return Some(args);
                }
                _ => return None,
            }
        }
    }

    fn parse_expr(&mut self) -> Option<ParsedCalc> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            let b = self.s.as_bytes();
            if self.pos >= b.len() {
                break;
            }
            match b[self.pos] {
                b'+' => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    self.take_node()?;
                    let scalar = lhs.scalar.zip(rhs.scalar).map(|(a, c)| a + c);
                    lhs = ParsedCalc {
                        expr: CalcExpr::Add(Box::new(lhs.expr), Box::new(rhs.expr)),
                        scalar,
                    };
                }
                b'-' => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    self.take_node()?;
                    let scalar = lhs.scalar.zip(rhs.scalar).map(|(a, c)| a - c);
                    lhs = ParsedCalc {
                        expr: CalcExpr::Sub(Box::new(lhs.expr), Box::new(rhs.expr)),
                        scalar,
                    };
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<ParsedCalc> {
        let mut lhs = self.parse_factor()?;
        loop {
            self.skip_ws();
            let b = self.s.as_bytes();
            if self.pos >= b.len() {
                break;
            }
            match b[self.pos] {
                b'*' => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    if let Some(k) = rhs.scalar {
                        self.take_node()?;
                        let scalar = lhs.scalar.map(|a| a * k);
                        lhs = ParsedCalc {
                            expr: CalcExpr::Mul(Box::new(lhs.expr), k),
                            scalar,
                        };
                    } else if let Some(k) = lhs.scalar {
                        self.take_node()?;
                        let scalar = rhs.scalar.map(|a| k * a);
                        lhs = ParsedCalc {
                            expr: CalcExpr::Mul(Box::new(rhs.expr), k),
                            scalar,
                        };
                    } else {
                        return None;
                    }
                }
                b'/' => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    let k = rhs.scalar?;
                    if k.abs() < 1e-6 {
                        return None;
                    }
                    self.take_node()?;
                    let scalar = lhs.scalar.map(|a| a / k);
                    lhs = ParsedCalc {
                        expr: CalcExpr::Div(Box::new(lhs.expr), k),
                        scalar,
                    };
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_factor(&mut self) -> Option<ParsedCalc> {
        if self.depth >= MAX_CSS_DEPTH {
            return None;
        }
        self.depth += 1;
        let res = self.parse_factor_inner();
        self.depth -= 1;
        res
    }

    fn parse_factor_inner(&mut self) -> Option<ParsedCalc> {
        self.skip_ws();
        let b = self.s.as_bytes();
        if self.pos >= b.len() {
            return None;
        }
        let sign = if b[self.pos] == b'-' {
            self.pos += 1;
            self.skip_ws();
            -1.0
        } else if b[self.pos] == b'+' {
            self.pos += 1;
            self.skip_ws();
            1.0
        } else {
            1.0
        };
        let b = self.s.as_bytes();
        if self.pos >= b.len() {
            return None;
        }
        let rest = &self.s[self.pos..];
        if rest.starts_with("calc(") {
            self.pos += 5;
            let val = self.parse_expr()?;
            self.skip_ws();
            if self.s.as_bytes().get(self.pos) != Some(&b')') {
                return None;
            }
            self.pos += 1;
            return self.maybe_negate(val, sign);
        }
        if rest.starts_with("min(") {
            self.pos += 4;
            let args = self.parse_arg_list()?;
            if args.is_empty() {
                return None;
            }
            self.take_node()?;
            return self.maybe_negate(
                ParsedCalc {
                    expr: CalcExpr::Min(args),
                    scalar: None,
                },
                sign,
            );
        }
        if rest.starts_with("max(") {
            self.pos += 4;
            let args = self.parse_arg_list()?;
            if args.is_empty() {
                return None;
            }
            self.take_node()?;
            return self.maybe_negate(
                ParsedCalc {
                    expr: CalcExpr::Max(args),
                    scalar: None,
                },
                sign,
            );
        }
        if rest.starts_with("clamp(") {
            self.pos += 6;
            let mut args = self.parse_arg_list()?;
            if args.len() != 3 {
                return None;
            }
            let hi = args.pop()?;
            let val = args.pop()?;
            let lo = args.pop()?;
            self.take_node()?;
            return self.maybe_negate(
                ParsedCalc {
                    expr: CalcExpr::Clamp(Box::new(lo), Box::new(val), Box::new(hi)),
                    scalar: None,
                },
                sign,
            );
        }
        if b[self.pos] == b'(' {
            self.pos += 1;
            let val = self.parse_expr()?;
            self.skip_ws();
            if self.s.as_bytes().get(self.pos) != Some(&b')') {
                return None;
            }
            self.pos += 1;
            return self.maybe_negate(val, sign);
        }
        let start = self.pos;
        while self.pos < b.len() && (b[self.pos].is_ascii_digit() || b[self.pos] == b'.') {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let num = self.s[start..self.pos].parse::<f32>().ok().filter(|v| v.is_finite())? * sign;
        if self.s.as_bytes().get(self.pos) == Some(&b'%') {
            self.pos += 1;
            self.take_node()?;
            return Some(ParsedCalc {
                expr: CalcExpr::Pct(num),
                scalar: None,
            });
        }
        let ustart = self.pos;
        while self.pos < b.len() && b[self.pos].is_ascii_alphabetic() {
            self.pos += 1;
        }
        let unit = &self.s[ustart..self.pos];
        let (px, scalar) = match unit {
            "" => (num, Some(num)),
            "px" => (num, None),
            "rem" => (num * self.rem, None),
            "em" => (num * self.em, None),
            "ch" => (num * 0.5 * self.em, None),
            "pt" => (num * 96.0 / 72.0, None),
            "vw" => (num * self.vw / 100.0, None),
            "vh" | "dvh" | "svh" | "lvh" => (num * self.vh / 100.0, None),
            "vmin" => (num * self.vw.min(self.vh) / 100.0, None),
            "vmax" => (num * self.vw.max(self.vh) / 100.0, None),
            _ => return None,
        };
        self.take_node()?;
        Some(ParsedCalc {
            expr: CalcExpr::Px(px),
            scalar,
        })
    }
}

pub fn parse_calc_expr(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<CalcExpr> {
    let low = v.trim().to_ascii_lowercase();
    if !(low.starts_with("calc(")
        || low.starts_with("min(")
        || low.starts_with("max(")
        || low.starts_with("clamp("))
    {
        return None;
    }
    let mut p = CalcParser { s: &low, pos: 0, depth: 0, nodes: 0, em, rem, vw, vh };
    let val = p.parse_expr()?;
    p.skip_ws();
    (p.pos == low.len()).then_some(val.expr)
}

pub fn parse_len(s: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    if t == "0" {
        return Some(0.0);
    }
    let val = if t.starts_with("calc(")
        || t.starts_with("min(")
        || t.starts_with("max(")
        || t.starts_with("clamp(")
    {
        let expr = parse_calc_expr(&t, em, rem, vw, vh)?;
        (!expr.has_pct()).then_some(expr.eval(0.0))
    } else if let Some(n) = t.strip_suffix("px") {
        n.trim().parse::<f32>().ok()
    } else if let Some(n) = t.strip_suffix("rem") {
        n.trim().parse::<f32>().ok().map(|v| v * rem)
    } else if let Some(n) = t.strip_suffix("em") {
        n.trim().parse::<f32>().ok().map(|v| v * em)
    } else if let Some(n) = t.strip_suffix("ch") {
        n.trim().parse::<f32>().ok().map(|v| v * 0.5 * em)
    } else if let Some(n) = t.strip_suffix("pt") {
        n.trim().parse::<f32>().ok().map(|v| v * 96.0 / 72.0)
    } else if let Some(n) = t
        .strip_suffix("dvh")
        .or_else(|| t.strip_suffix("svh"))
        .or_else(|| t.strip_suffix("lvh"))
    {
        n.trim().parse::<f32>().ok().map(|v| v * vh / 100.0)
    } else if let Some(n) = t.strip_suffix("vmin") {
        n.trim().parse::<f32>().ok().map(|v| v * vw.min(vh) / 100.0)
    } else if let Some(n) = t.strip_suffix("vmax") {
        n.trim().parse::<f32>().ok().map(|v| v * vw.max(vh) / 100.0)
    } else if let Some(n) = t.strip_suffix("vw") {
        n.trim().parse::<f32>().ok().map(|v| v * vw / 100.0)
    } else if let Some(n) = t.strip_suffix("vh") {
        n.trim().parse::<f32>().ok().map(|v| v * vh / 100.0)
    } else {
        None
    };
    val.filter(|v| v.is_finite())
}

fn parse_color_with_current(s: &str, current: Color) -> Option<Color> {
    if s.trim().eq_ignore_ascii_case("currentcolor") {
        return Some(current);
    }
    parse_color(s)
}

fn parse_hue_deg(s: &str) -> Option<f32> {
    let t = s.trim();
    let deg = if let Some(n) = t.strip_suffix("deg") {
        n.trim().parse::<f32>().ok()
    } else if let Some(n) = t.strip_suffix("rad") {
        n.trim().parse::<f32>().ok().map(|r| r.to_degrees())
    } else if let Some(n) = t.strip_suffix("turn") {
        n.trim().parse::<f32>().ok().map(|u| u * 360.0)
    } else if let Some(n) = t.strip_suffix("grad") {
        n.trim().parse::<f32>().ok().map(|g| g * 0.9)
    } else {
        t.parse::<f32>().ok()
    };
    deg.filter(|v| v.is_finite())
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    (
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

pub fn parse_color(s: &str) -> Option<Color> {
    let t = s.trim().to_ascii_lowercase();
    if t == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    if let Some(hex) = t.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        return match hex.len() {
            3 => {
                let d = |i| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|v| v * 17);
                Some(Color { r: d(0)?, g: d(1)?, b: d(2)?, a: 255 })
            }
            4 => {
                let d = |i| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|v| v * 17);
                Some(Color { r: d(0)?, g: d(1)?, b: d(2)?, a: d(3)? })
            }
            6 => {
                let d = |i| u8::from_str_radix(&hex[i..i + 2], 16).ok();
                Some(Color { r: d(0)?, g: d(2)?, b: d(4)?, a: 255 })
            }
            8 => {
                let d = |i| u8::from_str_radix(&hex[i..i + 2], 16).ok();
                Some(Color { r: d(0)?, g: d(2)?, b: d(4)?, a: d(6)? })
            }
            _ => None,
        };
    }
    if let Some(inner) = t
        .strip_prefix("rgba(")
        .or_else(|| t.strip_prefix("rgb("))
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let chan = |p: &str| -> Option<u8> {
                if let Some(pct) = p.strip_suffix('%') {
                    Some(
                        (pct.parse::<f32>()
                            .ok()
                            .filter(|v| v.is_finite())?
                            .clamp(0.0, 100.0)
                            * 2.55)
                            .round() as u8,
                    )
                } else {
                    Some(
                        p.parse::<f32>()
                            .ok()
                            .filter(|v| v.is_finite())?
                            .clamp(0.0, 255.0)
                            .round() as u8,
                    )
                }
            };
            let a = if let Some(ap) = parts.get(3) {
                if let Some(pct) = ap.strip_suffix('%') {
                    (pct.parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite())?
                        .clamp(0.0, 100.0)
                        * 2.55)
                        .round() as u8
                } else {
                    (ap.parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite())?
                        .clamp(0.0, 1.0)
                        * 255.0)
                        .round() as u8
                }
            } else {
                255
            };
            return Some(Color { r: chan(parts[0])?, g: chan(parts[1])?, b: chan(parts[2])?, a });
        }
    }
    if let Some(inner) = t
        .strip_prefix("hsla(")
        .or_else(|| t.strip_prefix("hsl("))
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let h = parse_hue_deg(parts[0])?;
            let sat = parts[1]
                .strip_suffix('%')?
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())?
                .clamp(0.0, 100.0)
                / 100.0;
            let lit = parts[2]
                .strip_suffix('%')?
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())?
                .clamp(0.0, 100.0)
                / 100.0;
            let a = if let Some(ap) = parts.get(3) {
                if let Some(pct) = ap.strip_suffix('%') {
                    (pct.parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite())?
                        .clamp(0.0, 100.0)
                        * 2.55)
                        .round() as u8
                } else {
                    (ap.parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite())?
                        .clamp(0.0, 1.0)
                        * 255.0)
                        .round() as u8
                }
            } else {
                255
            };
            let (r, g, b) = hsl_to_rgb(h, sat, lit);
            return Some(Color { r, g, b, a });
        }
    }
    named_color(&t)
}

fn named_color(name: &str) -> Option<Color> {
    let rgb = match name {
        "black" => 0x000000, "white" => 0xffffff, "red" => 0xff0000, "green" => 0x008000,
        "blue" => 0x0000ff, "yellow" => 0xffff00, "cyan" | "aqua" => 0x00ffff,
        "magenta" | "fuchsia" => 0xff00ff, "silver" => 0xc0c0c0, "gray" | "grey" => 0x808080,
        "maroon" => 0x800000, "olive" => 0x808000, "lime" => 0x00ff00, "teal" => 0x008080,
        "navy" => 0x000080, "purple" => 0x800080, "orange" => 0xffa500, "pink" => 0xffc0cb,
        "brown" => 0xa52a2a, "gold" => 0xffd700, "indigo" => 0x4b0082, "violet" => 0xee82ee,
        "coral" => 0xff7f50, "crimson" => 0xdc143c, "tomato" => 0xff6347, "salmon" => 0xfa8072,
        "chocolate" => 0xd2691e, "khaki" => 0xf0e68c, "beige" => 0xf5f5dc, "ivory" => 0xfffff0,
        "lavender" => 0xe6e6fa, "plum" => 0xdda0dd, "orchid" => 0xda70d6, "tan" => 0xd2b48c,
        "wheat" => 0xf5deb3, "linen" => 0xfaf0e6, "azure" => 0xf0ffff, "honeydew" => 0xf0fff0,
        "mintcream" => 0xf5fffa, "aliceblue" => 0xf0f8ff, "ghostwhite" => 0xf8f8ff,
        "whitesmoke" => 0xf5f5f5, "gainsboro" => 0xdcdcdc, "lightgray" | "lightgrey" => 0xd3d3d3,
        "darkgray" | "darkgrey" => 0xa9a9a9, "dimgray" | "dimgrey" => 0x696969,
        "slategray" | "slategrey" => 0x708090, "darkslategray" | "darkslategrey" => 0x2f4f4f,
        "lightslategray" => 0x778899, "steelblue" => 0x4682b4, "royalblue" => 0x4169e1,
        "dodgerblue" => 0x1e90ff, "deepskyblue" => 0x00bfff, "skyblue" => 0x87ceeb,
        "lightblue" => 0xadd8e6, "cornflowerblue" => 0x6495ed, "darkblue" => 0x00008b,
        "mediumblue" => 0x0000cd, "midnightblue" => 0x191970, "slateblue" => 0x6a5acd,
        "seagreen" => 0x2e8b57, "forestgreen" => 0x228b22, "darkgreen" => 0x006400,
        "limegreen" => 0x32cd32, "lightgreen" => 0x90ee90, "palegreen" => 0x98fb98,
        "mediumseagreen" => 0x3cb371, "springgreen" => 0x00ff7f, "turquoise" => 0x40e0d0,
        "darkred" => 0x8b0000, "firebrick" => 0xb22222, "indianred" => 0xcd5c5c,
        "darkorange" => 0xff8c00, "orangered" => 0xff4500, "hotpink" => 0xff69b4,
        "deeppink" => 0xff1493, "darkviolet" => 0x9400d3, "darkmagenta" => 0x8b008b,
        "snow" => 0xfffafa, "seashell" => 0xfff5ee, "oldlace" => 0xfdf5e6,
        "floralwhite" => 0xfffaf0, "antiquewhite" => 0xfaebd7, "bisque" => 0xffe4c4,
        "moccasin" => 0xffe4b5, "peachpuff" => 0xffdab9, "peru" => 0xcd853f,
        "sienna" => 0xa0522d, "saddlebrown" => 0x8b4513,
        _ => return None,
    };
    Some(Color { r: (rgb >> 16) as u8, g: (rgb >> 8) as u8, b: rgb as u8, a: 255 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::html;

    #[test]
    fn cascade_specificity_important_and_media() {
        let doc = html::parse_html(
            r#"<html><body><div id="hero" class="box" style="color: green">Hi</div><p class="dark-only">Yo</p></body></html>"#,
        );
        let sheet = parse_css(
            r#"
            #hero { color: red; background-color: #f0f0f2; width: 600px; margin: 2em auto; }
            .box { color: blue !important; padding: 12px 24px; }
            @media (prefers-color-scheme: dark) { .dark-only { color: #ff7a2f; } }
            "#,
        );
        let styles = compute_styles(&doc, &[sheet], true, 1200.0, 800.0, None, None);
        let hero = doc.get_element_by_id("hero").unwrap();
        let st = &styles[hero.0];
        assert_eq!(st.color, parse_color("blue").unwrap());
        assert_eq!(st.background, parse_color("#f0f0f2").unwrap());
        assert!(st.margin_auto_x);
        assert_eq!(st.margin.top, 32.0);
        assert_eq!(st.padding.left, 24.0);
        assert_eq!(st.width, SizeVal::Px(600.0));

        let p = doc.query_selector(doc.root, "p.dark-only").unwrap();
        assert_eq!(styles[p.0].color, parse_color("#ff7a2f").unwrap());
    }

    #[test]
    fn font_face_grid_positioning_and_transforms() {
        let sheet = parse_css_with_base(
            r#"
            @font-face {
                font-family: "MyWebFont";
                font-weight: 700;
                src: url("data:font/ttf;base64,AAAA") format("truetype"), url("../fonts/m.woff") format("woff");
            }
            .grid { display: grid; grid-template-columns: repeat(3, 1fr) minmax(100px, 2fr); gap: 8px 16px; }
            .card { position: absolute; inset: 10px 20px; z-index: 5; transform: translate(50%, -10px) rotate(45deg); font-family: "MyWebFont", sans-serif; }
            "#,
            Some("https://example.com/css/app.css".into()),
        );
        assert_eq!(sheet.font_faces.len(), 1);
        assert_eq!(sheet.font_faces[0].family, "MyWebFont");
        assert_eq!(sheet.font_faces[0].font_weight, 700);
        assert_eq!(sheet.font_faces[0].src_urls.len(), 2);
        assert_eq!(sheet.font_faces[0].src_urls[0].0, "data:font/ttf;base64,AAAA");

        let doc = html::parse_html(r#"<div class="grid"><div class="card"><span>Hi</span></div></div>"#);
        let styles = compute_styles(&doc, &[sheet], false, 1200.0, 800.0, None, None);
        let grid = doc.query_selector(doc.root, ".grid").unwrap();
        assert_eq!(styles[grid.0].display, Display::Grid);
        assert_eq!(styles[grid.0].grid_template_cols.len(), 4);
        assert_eq!(styles[grid.0].row_gap, 8.0);
        assert_eq!(styles[grid.0].col_gap, 16.0);

        let span = doc.query_selector(doc.root, "span").unwrap();
        assert_eq!(styles[span.0].font_family, vec!["MyWebFont", "sans-serif"]);
        let card = doc.query_selector(doc.root, ".card").unwrap();
        assert_eq!(styles[card.0].position, Position::Absolute);
        assert_eq!(styles[card.0].top, SizeVal::Px(10.0));
        assert_eq!(styles[card.0].right, SizeVal::Px(20.0));
        assert_eq!(styles[card.0].z_index, Some(5));
        assert_eq!(styles[card.0].transform.len(), 2);
    }

    #[test]
    fn vars_calc_modern_colors_layers_media_and_cascade() {
        let doc = html::parse_html(
            r#"<html><body>
            <div id="a" bgcolor="red" data-k="1,2">
              <span id="b"></span>
              <span id="c"></span>
            </div>
            <div id="d"></div>
            </body></html>"#,
        );
        let sheet = parse_css(
            r#"
            @layer base {
                :root { --accent: rgb(255 0 128 / 0.5); --pad: calc((10px + 2px) * 2 / 3); --cyc: var(--cyc2); --cyc2: var(--cyc); }
                #a { background: hsl(120 100% 50%); color: #112233; font-size: 20px; padding: 1em; margin-left: auto; border: solid currentColor; }
                #a[data-k="1,2"], #nope { border-top: thin solid var(--missing, red); }
                #b { width: calc(10px + var(--pad)); border-bottom: none; color: var(--accent); margin-right: var(--cyc, 4px); }
                #c { color: initial; background-color: inherit; border-left: thick solid black; }
            }
            @supports (display: grid) {
                @media not print, (min-width: 80em) {
                    #d { width: 123px; }
                }
            }
            "#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);
        let a = &styles[doc.get_element_by_id("a").unwrap().0];
        assert_eq!(a.background, Color { r: 0, g: 255, b: 0, a: 255 });
        assert_eq!(a.padding.top, 20.0);
        assert!(a.margin_auto_left && !a.margin_auto_right && !a.margin_auto_x);
        assert_eq!(a.border_width.right, 3.0);
        assert_eq!(a.border_width.top, 1.0);
        assert_eq!(a.border_color, Color { r: 0xff, g: 0, b: 0, a: 255 });

        let b = &styles[doc.get_element_by_id("b").unwrap().0];
        assert_eq!(b.width, SizeVal::Px(18.0));
        assert_eq!(b.border_width.bottom, 0.0);
        assert_eq!(b.color, Color { r: 255, g: 0, b: 128, a: 128 });
        assert_eq!(b.margin.right, 4.0);

        let c = &styles[doc.get_element_by_id("c").unwrap().0];
        assert_eq!(c.color, Color::BLACK);
        assert_eq!(c.background, Color { r: 0, g: 255, b: 0, a: 255 });
        assert_eq!(c.border_width.left, 5.0);

        let d = &styles[doc.get_element_by_id("d").unwrap().0];
        assert_eq!(d.width, SizeVal::Px(123.0));
    }

    #[test]
    fn media_height_and_orientation() {
        assert!(media_matches("(min-height: 500px) and (max-height: 900px)", false, 1200.0, 720.0));
        assert!(!media_matches("(min-height: 800px)", false, 1200.0, 720.0));
        assert!(!media_matches("(max-height: 600px)", false, 1200.0, 720.0));
        assert!(media_matches("(orientation: landscape)", false, 1200.0, 720.0));
        assert!(!media_matches("(orientation: portrait)", false, 1200.0, 720.0));
        assert!(media_matches("(orientation: portrait)", false, 720.0, 1200.0));
        assert!(media_matches("(orientation: portrait)", false, 800.0, 800.0));
        assert!(!media_matches("(orientation: landscape)", false, 800.0, 800.0));
    }

    #[test]
    fn gradients_and_background_image_urls() {
        let doc = html::parse_html(
            r#"<div id="lin"></div><div id="rad"></div><div id="u"></div><div id="dir"></div>"#,
        );
        let sheet = parse_css(
            r#"
            #lin { background: linear-gradient(90deg, #ff0000 0%, #0000ff 100%); }
            #rad { background-image: radial-gradient(circle at center, #ffffff 0%, #000000 100%); }
            #u { background: #112233 url("https://example.com/bg.png") no-repeat; }
            #dir { background-image: linear-gradient(to top right, rgba(255, 0, 0, 0.5), blue); }
            "#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 1200.0, 800.0, None, None);

        let lin = &styles[doc.get_element_by_id("lin").unwrap().0];
        assert_eq!(
            lin.background_image,
            BackgroundImage::LinearGradient {
                angle_deg: 90.0,
                stops: vec![
                    GradientStop { color: Color { r: 255, g: 0, b: 0, a: 255 }, pos: Some(0.0) },
                    GradientStop { color: Color { r: 0, g: 0, b: 255, a: 255 }, pos: Some(1.0) },
                ],
            }
        );

        let rad = &styles[doc.get_element_by_id("rad").unwrap().0];
        assert_eq!(
            rad.background_image,
            BackgroundImage::RadialGradient {
                stops: vec![
                    GradientStop { color: Color::WHITE, pos: Some(0.0) },
                    GradientStop { color: Color::BLACK, pos: Some(1.0) },
                ],
            }
        );

        let u = &styles[doc.get_element_by_id("u").unwrap().0];
        assert_eq!(u.background, Color { r: 0x11, g: 0x22, b: 0x33, a: 255 });
        assert_eq!(u.background_image, BackgroundImage::Url("https://example.com/bg.png".into()));

        let dir = &styles[doc.get_element_by_id("dir").unwrap().0];
        assert_eq!(
            dir.background_image,
            BackgroundImage::LinearGradient {
                angle_deg: 45.0,
                stops: vec![
                    GradientStop { color: Color { r: 255, g: 0, b: 0, a: 128 }, pos: None },
                    GradientStop { color: Color { r: 0, g: 0, b: 255, a: 255 }, pos: None },
                ],
            }
        );
    }

    #[test]
    fn box_shadow_flex_and_calc_functions() {
        let doc = html::parse_html(r#"<div id="card"></div><div id="item"></div>"#);
        let sheet = parse_css(
            r#"
            #card {
                box-shadow: 0 4px 12px rgba(0, 0, 0, 0.3), inset 1px 2px 3px 4px #ff0000;
                width: calc(100% - 240px);
                max-width: min(100%, 600px);
                font-size: clamp(12px, 2vw, 24px);
            }
            #item {
                flex: 1 0 240px;
                order: -2;
            }
            "#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);

        let card = &styles[doc.get_element_by_id("card").unwrap().0];
        assert_eq!(card.box_shadows.len(), 2);
        assert_eq!(
            card.box_shadows[0],
            BoxShadow {
                offset_x: 0.0,
                offset_y: 4.0,
                blur: 12.0,
                spread: 0.0,
                color: Color { r: 0, g: 0, b: 0, a: 77 },
                inset: false,
            }
        );
        assert_eq!(
            card.box_shadows[1],
            BoxShadow {
                offset_x: 1.0,
                offset_y: 2.0,
                blur: 3.0,
                spread: 4.0,
                color: Color { r: 255, g: 0, b: 0, a: 255 },
                inset: true,
            }
        );
        assert_eq!(card.width_calc.as_ref().unwrap().eval(1000.0), 760.0);
        assert_eq!(card.max_width_calc.as_ref().unwrap().eval(800.0), 600.0);
        assert_eq!(card.max_width_calc.as_ref().unwrap().eval(400.0), 400.0);
        assert_eq!(card.font_size, 16.0);
        assert_eq!(parse_calc_expr("clamp(12px, 2vw, 24px)", 16.0, 16.0, 400.0, 600.0).unwrap().eval(0.0), 12.0);
        assert_eq!(parse_calc_expr("clamp(12px, 2vw, 24px)", 16.0, 16.0, 2000.0, 600.0).unwrap().eval(0.0), 24.0);
        assert_eq!(SizeVal::Pct(50.0).resolve(400.0), Some(200.0));
        assert_eq!(SizeVal::Auto.resolve(400.0), None);

        let item = &styles[doc.get_element_by_id("item").unwrap().0];
        assert_eq!(item.flex_grow, 1.0);
        assert_eq!(item.flex_shrink, 0.0);
        assert_eq!(item.flex_basis, SizeVal::Px(240.0));
        assert_eq!(item.order, -2);
    }

    #[test]
    fn pseudo_elements_and_layer_cascade_order() {
        let doc = html::parse_html(r#"<div id="host" class="tag">Body</div>"#);
        let sheet = parse_css(
            r#"
            @layer base, theme;
            @layer theme {
                .tag { color: rgb(10, 20, 30); background-color: rgb(1, 2, 3) !important; }
            }
            @layer base {
                .tag { color: rgb(200, 0, 0); background-color: rgb(9, 8, 7) !important; }
            }
            #host::before { content: "hi"; color: red; }
            #host:after { content: ""; display: inline-block; }
            "#,
        );
        let sheets = [sheet];
        let styles = compute_styles(&doc, &sheets, false, 800.0, 600.0, None, None);
        let host = doc.get_element_by_id("host").unwrap();
        assert_eq!(styles[host.0].color, Color { r: 10, g: 20, b: 30, a: 255 });
        assert_eq!(styles[host.0].background, Color { r: 9, g: 8, b: 7, a: 255 });
        assert_eq!(styles[host.0].content, None);

        let pseudos = compute_pseudo_styles(&doc, &sheets, false, 800.0, 600.0, None, None, &styles);
        let before = pseudos.before.get(&host).unwrap();
        assert_eq!(before.content.as_deref(), Some("hi"));
        assert_eq!(before.color, Color { r: 255, g: 0, b: 0, a: 255 });

        let after = pseudos.after.get(&host).unwrap();
        assert_eq!(after.content.as_deref(), Some(""));
        assert_eq!(after.display, Display::InlineBlock);

        let unlayered_sheet = parse_css(
            r#"
            @layer base, theme;
            #host { color: rgb(50, 60, 70); background-color: rgb(40, 40, 40) !important; }
            @layer theme { #host { color: rgb(1, 1, 1); background-color: rgb(80, 80, 80) !important; } }
            @layer base { #host { color: rgb(2, 2, 2); background-color: rgb(90, 90, 90) !important; } }
            "#,
        );
        let s2 = compute_styles(&doc, &[unlayered_sheet], false, 800.0, 600.0, None, None);
        assert_eq!(s2[host.0].color, Color { r: 50, g: 60, b: 70, a: 255 });
        assert_eq!(s2[host.0].background, Color { r: 90, g: 90, b: 90, a: 255 });
    }

    #[test]
    fn wave3a_props_vars_imports_calc_and_shadow_scoping() {
        let mut doc = html::parse_html(
            r#"<html><body>
            <div id="p"><div id="c"></div></div>
            <div id="b"></div>
            <div id="host"></div>
            </body></html>"#,
        );
        let host = doc.get_element_by_id("host").unwrap();
        let sr = doc.attach_shadow(host, true).unwrap();
        let s_style = doc.create_element("style", vec![]);
        let s_css = doc.create_text(".inner { color: #00ff00; }");
        doc.append_child(s_style, s_css);
        doc.append_child(sr, s_style);
        let inner = doc.create_element("span", vec![("class".into(), "inner outer".into())]);
        doc.append_child(sr, inner);

        let sheet = parse_css(
            r#"
            @import url("base.css");
            @import 'theme.css';
            #p { --x: 10px; visibility: hidden; }
            #c {
                --x: calc(var(--x) + 1px);
                width: var(--x);
                margin: 10px var(--missing);
                object-fit: cover;
                text-overflow: ellipsis;
                aspect-ratio: 16 / 9;
                background-size: contain;
                background-repeat: repeat-x;
                border-color: red green blue;
                border-left-color: #112233;
            }
            #b { border-color: #010203; }
            .outer { color: #ff0000; }
            "#,
        );
        assert_eq!(sheet.imports, vec!["base.css", "theme.css"]);
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);

        let c = &styles[doc.get_element_by_id("c").unwrap().0];
        assert_eq!(c.visibility, Visibility::Hidden);
        assert_eq!(c.width, SizeVal::Px(11.0));
        assert_eq!(c.margin.top, 0.0);
        assert_eq!(c.object_fit, ObjectFit::Cover);
        assert!(c.text_overflow_ellipsis);
        assert!((c.aspect_ratio.unwrap() - 16.0 / 9.0).abs() < 0.001);
        assert_eq!(c.background_size, BgSize::Contain);
        assert_eq!(c.background_repeat, BgRepeat::RepeatX);
        assert_eq!(c.border_colors[0], parse_color("red").unwrap());
        assert_eq!(c.border_colors[1], parse_color("green").unwrap());
        assert_eq!(c.border_colors[2], parse_color("blue").unwrap());
        assert_eq!(c.border_colors[3], Color { r: 0x11, g: 0x22, b: 0x33, a: 255 });
        assert_eq!(c.border_colors[3].to_hex(), "#112233");

        let b = &styles[doc.get_element_by_id("b").unwrap().0];
        assert_eq!(b.border_colors, [Color { r: 1, g: 2, b: 3, a: 255 }; 4]);
        assert_eq!(b.border_color, Color { r: 1, g: 2, b: 3, a: 255 });

        assert_eq!(parse_calc_expr("calc(-(10px + 20px))", 16.0, 16.0, 800.0, 600.0).unwrap().eval(0.0), -30.0);
        assert_eq!(parse_calc_expr("calc(10vmin + 4ch)", 16.0, 16.0, 800.0, 600.0).unwrap().eval(0.0), 92.0);
        assert_eq!(parse_calc_expr("calc(10vmax + 50dvh)", 16.0, 16.0, 800.0, 600.0).unwrap().eval(0.0), 380.0);

        let si = &styles[inner.0];
        assert_eq!(si.color, Color { r: 0, g: 255, b: 0, a: 255 });
    }

    #[test]
    fn wave1b_pass2_relative_bg_url_font_weight_and_unicode_range() {
        let sheet = parse_css_with_base(
            r#"
            @font-face {
                font-family: "Inter";
                font-weight: 500;
                unicode-range: U+0000-00FF, U+0131;
                src: url("../fonts/inter-500.woff2") format("woff2");
            }
            #rel { background-image: url(../img/a.svg); }
            #short { background: #ffffff url("../img/b.png") no-repeat; }
            #abs { background-image: url("https://cdn.example/c.png"); }
            #data { background-image: url("data:image/svg+xml;base64,AAAA"); }
            #parent { font-weight: 500; }
            #bold-sh { font: italic 600 18px/1.5 "Inter", sans-serif; }
            #light { font-weight: lighter; }
            "#,
            Some("https://example.com/assets/css/app.css".into()),
        );
        assert_eq!(sheet.font_faces.len(), 1);
        assert_eq!(sheet.font_faces[0].font_weight, 500);
        assert_eq!(
            sheet.font_faces[0].unicode_range.as_deref(),
            Some("U+0000-00FF, U+0131")
        );

        let doc = html::parse_html(
            r#"<div id="rel"></div><div id="short"></div><div id="abs"></div><div id="data"></div>
            <div id="parent"><span id="child"></span></div>
            <div id="bold-sh"></div><div id="light"></div>"#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);

        assert_eq!(
            styles[doc.get_element_by_id("rel").unwrap().0].background_image,
            BackgroundImage::Url("https://example.com/assets/img/a.svg".into())
        );
        assert_eq!(
            styles[doc.get_element_by_id("short").unwrap().0].background_image,
            BackgroundImage::Url("https://example.com/assets/img/b.png".into())
        );
        assert_eq!(
            styles[doc.get_element_by_id("abs").unwrap().0].background_image,
            BackgroundImage::Url("https://cdn.example/c.png".into())
        );
        assert_eq!(
            styles[doc.get_element_by_id("data").unwrap().0].background_image,
            BackgroundImage::Url("data:image/svg+xml;base64,AAAA".into())
        );

        let child = &styles[doc.get_element_by_id("child").unwrap().0];
        assert_eq!(child.font_weight, 500);
        assert!(!child.font_bold);

        let bold_sh = &styles[doc.get_element_by_id("bold-sh").unwrap().0];
        assert_eq!(bold_sh.font_weight, 600);
        assert!(bold_sh.font_bold);
        assert!(bold_sh.font_italic);
        assert_eq!(bold_sh.font_size, 18.0);
        assert!((bold_sh.line_height - 1.5).abs() < 0.001);
        assert_eq!(bold_sh.font_family, vec!["Inter", "sans-serif"]);

        let light = &styles[doc.get_element_by_id("light").unwrap().0];
        assert_eq!(light.font_weight, 300);
        assert!(!light.font_bold);
    }

    #[test]
    fn pass4_wave1b_specificity_radius_pct_svg_paint_and_bg_pos_size() {
        assert_eq!(specificity(".hover\\:bg-blue-500"), (0, 1, 0));
        assert_eq!(specificity(".bg-\\[\\#fff\\]"), (0, 1, 0));
        assert_eq!(specificity(".\\31 23"), (0, 1, 0));
        assert_eq!(specificity(":where(#a, .b, div)"), (0, 0, 0));
        assert_eq!(specificity("div:where(#a, .b)"), (0, 0, 1));
        assert_eq!(specificity(":is(#a, .b, div)"), (1, 0, 0));
        assert_eq!(specificity(":not(.foo, #bar)"), (1, 0, 0));
        assert_eq!(specificity("article:has(> h1, .hero#main)"), (1, 1, 1));
        assert_eq!(specificity("li:nth-child(2n+1)"), (0, 1, 1));
        assert_eq!(specificity("li:nth-child(odd)"), (0, 1, 1));
        assert_eq!(specificity("li:nth-last-child(even)"), (0, 1, 1));
        assert_eq!(specificity("li:nth-of-type(3n - 1)"), (0, 1, 1));
        assert_eq!(specificity("li:nth-last-of-type(2n+1)"), (0, 1, 1));
        assert_eq!(specificity("li:nth-child(2n+1 of .active, #first)"), (1, 1, 1));
        assert_eq!(specificity("div:nth-child(even of .card.featured)"), (0, 3, 1));

        let doc = html::parse_html(
            r#"<html><body>
                <div id="avatar"></div>
                <div id="px-override"></div>
                <div id="corner"></div>
                <div id="svg-parent" style="--accent: #22c55e;">
                    <svg id="icon"><path id="p1"/></svg>
                    <svg id="icon2"><path id="p2"/></svg>
                </div>
                <div id="bg1"></div>
                <div id="bg2"></div>
                <div id="bg3"></div>
            </body></html>"#,
        );
        let sheet = parse_css(
            r#"
            #avatar { border-radius: 50%; }
            #px-override { border-radius: 50%; border-radius: 12px; }
            #corner { border-top-left-radius: 25%; }
            #svg-parent { color: #e2e8f0; fill: currentColor; stroke: var(--accent); }
            #icon2 { fill: none; stroke: rgb(255, 0, 0); }
            #bg1 { background-position: right 20px; background-size: 20px 40px; }
            #bg2 { background-position-x: center; background-position-y: bottom; background-size: 50% auto; }
            #bg3 { background: #111 url("hero.png") no-repeat center top / 100% 100%; }
            "#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);

        let avatar = &styles[doc.get_element_by_id("avatar").unwrap().0];
        assert_eq!(avatar.border_radius_pct, Some(50.0));

        let px_ov = &styles[doc.get_element_by_id("px-override").unwrap().0];
        assert_eq!(px_ov.border_radius_pct, None);
        assert_eq!(px_ov.border_radius, 12.0);

        let corner = &styles[doc.get_element_by_id("corner").unwrap().0];
        assert_eq!(corner.border_radius_pct, Some(25.0));

        let p1 = &styles[doc.get_element_by_id("p1").unwrap().0];
        assert_eq!(p1.svg_fill.as_deref(), Some("currentColor"));
        assert_eq!(p1.svg_stroke.as_deref(), Some("#22c55e"));

        let p2 = &styles[doc.get_element_by_id("p2").unwrap().0];
        assert_eq!(p2.svg_fill.as_deref(), Some("none"));
        assert_eq!(p2.svg_stroke.as_deref(), Some("#ff0000"));

        let bg1 = &styles[doc.get_element_by_id("bg1").unwrap().0];
        assert_eq!(bg1.bg_pos_x, BgPos::Pct(100.0));
        assert_eq!(bg1.bg_pos_y, BgPos::Px(20.0));
        assert_eq!(bg1.background_size, BgSize::Dims(SizeVal::Px(20.0), SizeVal::Px(40.0)));

        let bg2 = &styles[doc.get_element_by_id("bg2").unwrap().0];
        assert_eq!(bg2.bg_pos_x, BgPos::Pct(50.0));
        assert_eq!(bg2.bg_pos_y, BgPos::Pct(100.0));
        assert_eq!(bg2.background_size, BgSize::Dims(SizeVal::Pct(50.0), SizeVal::Auto));

        let bg3 = &styles[doc.get_element_by_id("bg3").unwrap().0];
        assert_eq!(bg3.bg_pos_x, BgPos::Pct(50.0));
        assert_eq!(bg3.bg_pos_y, BgPos::Pct(0.0));
        assert_eq!(bg3.background_size, BgSize::Dims(SizeVal::Pct(100.0), SizeVal::Pct(100.0)));
        assert_eq!(bg3.background_repeat, BgRepeat::NoRepeat);
    }

    #[test]
    fn pass5_wave1b_non_finite_filtering_and_recursion_guards() {
        let doc = html::parse_html(
            r#"<html><body><div id="bad" style="width: nanpx; margin: infpx; opacity: nan; flex-grow: inf; flex-shrink: -inf; line-height: nan; grid-template-columns: nanfr inf%;"></div></body></html>"#,
        );
        let styles = compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let bad = &styles[doc.get_element_by_id("bad").unwrap().0];
        assert_eq!(bad.width, SizeVal::Auto);
        assert!(bad.margin.top.is_finite() && bad.margin.right.is_finite());
        assert!(bad.margin.bottom.is_finite() && bad.margin.left.is_finite());
        assert_eq!(bad.opacity, 1.0);
        assert_eq!(bad.flex_grow, 0.0);
        assert_eq!(bad.flex_shrink, 1.0);
        assert!(bad.line_height.is_finite());
        assert_eq!(bad.grid_template_cols, vec![GridTrack::Auto, GridTrack::Auto]);
        assert_eq!(parse_len("nanpx", 16.0, 16.0, 800.0, 600.0), None);
        assert_eq!(parse_len("infpx", 16.0, 16.0, 800.0, 600.0), None);
        assert_eq!(parse_len("-infrem", 16.0, 16.0, 800.0, 600.0), None);
        assert!(CalcExpr::Mul(Box::new(CalcExpr::Px(f32::MAX)), 10.0).eval(100.0).is_finite());

        let deep_calc = format!("calc({}1px{})", "(".repeat(160), ")".repeat(160));
        assert_eq!(parse_calc_expr(&deep_calc, 16.0, 16.0, 800.0, 600.0), None);

        let deep_media = format!("{}a {{ color: red; }}{}", "@media all { ".repeat(160), " }".repeat(160));
        let sheet = parse_css(&deep_media);
        assert!(sheet.rules.is_empty());

        let deep_not = format!("{}div{}", ":not(".repeat(160), ")".repeat(160));
        let sp = specificity(&deep_not);
        assert_eq!(sp, (0, 0, 0));

        let deep_repeat = format!("{}1fr{}", "repeat(2, ".repeat(100), ")".repeat(100));
        let tracks = parse_grid_tracks(&deep_repeat, 16.0, 16.0, 800.0, 600.0, 0);
        assert!(tracks.is_empty());
    }

    #[test]
    fn pass6_wave1b_utf8_safety_grid_repeat_oom_and_var_depth() {
        let css_src = r#"
            @import ああ;
            @日本語;
            @layer 日本語 {
                .日本語 { color: #á; }
                [aria-label="Tìm kiếm"] { background: ああ; color: #éé; }
            }
        "#;
        let sheet = parse_css(css_src);
        let doc = html::parse_html(
            r##"<html><body><div id="jp" class="日本語" aria-label="Tìm kiếm" style="background: ああ; color: #éé;">Hi</div></body></html>"##,
        );
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);
        assert!(styles[doc.get_element_by_id("jp").unwrap().0].opacity.is_finite());
        assert_eq!(parse_color("#á"), None);
        assert_eq!(parse_color("#éé"), None);
        assert_eq!(parse_color("#aá"), None);
        assert_eq!(split_pseudo_element(".日本語"), (".日本語", None));
        assert_eq!(split_pseudo_element("[aria-label=\"Tìm kiếm\"]"), ("[aria-label=\"Tìm kiếm\"]", None));
        assert_eq!(strip_css_fn("ああ", "url("), None);
        assert_eq!(parse_import_url("@import ああ"), None);
        assert_eq!(parse_layer_header("@日本語"), None);

        let nested_repeat = "repeat(64, repeat(64, repeat(64, repeat(64, repeat(64, 1fr)))))";
        let tracks = parse_grid_tracks(nested_repeat, 16.0, 16.0, 800.0, 600.0, 0);
        assert_eq!(tracks.len(), MAX_GRID_TRACKS);

        let deep_var = format!("{}red{}", "var(--b, ".repeat(300), ")".repeat(300));
        assert!(!var_refs_name(&deep_var, "--a", 0));
        assert!(var_refs_name(&deep_var, "--b", 0));
        let var_sheet = parse_css(&format!("#jp {{ --a: {deep_var}; }}"));
        let styles_var = compute_styles(&doc, &[var_sheet], false, 800.0, 600.0, None, None);
        assert!(styles_var[doc.get_element_by_id("jp").unwrap().0].opacity.is_finite());
    }

    #[test]
    fn pass7_css_var_billion_laughs_and_nested_doubling_bounded() {
        let mut vars = HashMap::new();
        vars.insert("--v0".to_string(), "0123456789".to_string());
        for i in 1..=9 {
            let prev = format!("var(--v{})", i - 1);
            let rhs = vec![prev.as_str(); 10].join(" ");
            vars.insert(format!("--v{i}"), rhs);
        }
        assert!(resolve_vars("var(--v1)", &vars, 0).is_some());
        assert_eq!(resolve_vars("var(--v9)", &vars, 0), None);
        assert_eq!(resolve_vars("var(--v9, red)", &vars, 0), None);
        assert_eq!(resolve_vars(&"a".repeat(MAX_CSS_VAR_LEN + 1), &vars, 0), None);

        let mut doc = html::parse_html("<html><body><div id=\"seed\" style=\"--a: 0123456789abcdef;\"></div></body></html>");
        let mut cur = doc.get_element_by_id("seed").unwrap();
        for _ in 0..30 {
            let next = doc.create_element("div", vec![("style".into(), "--a: var(--a) var(--a);".into())]);
            doc.append_child(cur, next);
            cur = next;
        }
        let huge_val = format!("--huge: {};", "x".repeat(MAX_CSS_VAR_LEN + 64));
        let huge_el = doc.create_element("div", vec![("style".into(), huge_val)]);
        doc.append_child(cur, huge_el);

        let styles = compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        for st in &styles {
            for v in st.vars.values() {
                assert!(v.len() <= MAX_CSS_VAR_LEN);
            }
        }
        assert!(!styles[huge_el.0].vars.contains_key("--huge"));
    }

    #[test]
    fn pass7_calc_node_limit_prevents_left_skewed_stack_overflow() {
        let chained_mul = format!("calc(1px{})", "*1".repeat(1000));
        assert_eq!(parse_calc_expr(&chained_mul, 16.0, 16.0, 800.0, 600.0), None);

        let chained_add = format!("calc(1px{})", "+1px".repeat(300));
        assert_eq!(parse_calc_expr(&chained_add, 16.0, 16.0, 800.0, 600.0), None);

        let valid = format!("calc(1px{})", "+1px".repeat(20));
        assert_eq!(parse_calc_expr(&valid, 16.0, 16.0, 800.0, 600.0).unwrap().eval(0.0), 21.0);
    }

    #[test]
    fn pass8_large_non_var_decl_allowed_while_var_billion_laughs_blocked() {
        let data_url = format!("data:image/png;base64,{}", "A".repeat(20_480));
        assert!(data_url.len() > MAX_CSS_VAR_LEN);

        let mut css_src = format!(
            "#sheet-bg {{ background-image: url(\"{data_url}\"); }}\n:root {{ --v0: 0123456789; "
        );
        for i in 1..=9 {
            let prev = format!("var(--v{})", i - 1);
            let rhs = vec![prev.as_str(); 10].join(" ");
            css_src.push_str(&format!("--v{i}: {rhs}; "));
        }
        css_src.push_str(
            "--ok: #123456; }\n#bl-lower { color: var(--v9, #ff0000); }\n#bl-upper { background-image: VAR(--v9, url(\"https://example.com/x.png\")); }\n#ok-var { color: var(--ok); }",
        );
        let sheet = parse_css(&css_src);

        let mut doc = html::parse_html(
            r#"<html><body><div id="sheet-bg"></div><div id="bl-lower"></div><div id="bl-upper"></div><div id="ok-var"></div></body></html>"#,
        );
        let body = doc.nodes.iter().position(|n| matches!(&n.kind, NodeKind::Element(e) if e.tag == "body")).unwrap();
        let inline_bg = doc.create_element(
            "div",
            vec![("style".into(), format!("background-image: url(\"{data_url}\");"))],
        );
        doc.append_child(NodeId(body), inline_bg);

        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);
        assert_eq!(
            styles[doc.get_element_by_id("sheet-bg").unwrap().0].background_image,
            BackgroundImage::Url(data_url.clone())
        );
        assert_eq!(
            styles[inline_bg.0].background_image,
            BackgroundImage::Url(data_url)
        );
        let bl_lower_color = styles[doc.get_element_by_id("bl-lower").unwrap().0].color;
        assert_eq!(bl_lower_color, styles[body].color);
        assert_ne!(bl_lower_color, parse_color("#ff0000").unwrap());
        assert_eq!(
            styles[doc.get_element_by_id("bl-upper").unwrap().0].background_image,
            BackgroundImage::None
        );
        assert_eq!(
            styles[doc.get_element_by_id("ok-var").unwrap().0].color,
            parse_color("#123456").unwrap()
        );
    }

    #[test]
    fn pass9_unclosed_paren_var_and_url_linear_time() {
        let base_str = "https://example.com/assets/css/app.css";
        let base = ParsedUrl::parse(base_str).unwrap();

        let var_unclosed = "var(".repeat(50_000);
        let var_one_close = format!("{var_unclosed})");
        let var_tail_hit = format!("{var_unclosed}--target)");
        assert!(!var_refs_name(&var_unclosed, "--a", 0));
        assert!(!var_refs_name(&var_one_close, "--a", 0));
        assert!(var_refs_name(&var_tail_hit, "--target", 0));
        assert!(!var_refs_name(&var_tail_hit, "--other", 0));

        let url_unclosed = "url(".repeat(50_000);
        let url_one_close = format!("{url_unclosed})");
        let url_tail_rel = format!("{url_unclosed}../img/pic.png)");
        assert_eq!(resolve_css_urls(&url_unclosed, &base), url_unclosed);
        assert_eq!(resolve_css_urls(&url_one_close, &base), url_one_close);
        assert!(
            resolve_css_urls(&url_tail_rel, &base)
                .ends_with(r#"url("https://example.com/assets/img/pic.png")"#)
        );

        let doc = html::parse_html(
            r#"<html><body>
                <div id="v1"></div><div id="v2"></div><div id="v3"></div>
                <div id="u1"></div><div id="u2"></div>
                <div id="parent-v"><div id="child-v"></div><div id="child-long"></div></div>
                <div id="nested-url"></div>
            </body></html>"#,
        );
        let var_in_limit = "var(".repeat(3_000);
        let long_nested_var = format!("var(--{}, var(--a))", "x".repeat(260));
        let sheets = vec![
            parse_css_with_base(&format!("#v1 {{ --a: {var_unclosed} }}"), Some(base_str.into())),
            parse_css_with_base(&format!("#v2 {{ --a: {var_one_close} }}"), Some(base_str.into())),
            parse_css_with_base(&format!("#v3 {{ --a: {var_in_limit} }}"), Some(base_str.into())),
            parse_css_with_base(
                &format!("#u1 {{ background-image: {url_unclosed} }}"),
                Some(base_str.into()),
            ),
            parse_css_with_base(
                &format!("#u2 {{ background-image: {url_one_close} }}"),
                Some(base_str.into()),
            ),
            parse_css_with_base(
                &format!(
                    r#"
                    #parent-v {{ --a: #112233; --b: #445566; }}
                    #child-v {{ --a: var(--missing, var(--a)); color: var(--a); background-color: var(--undef, var(--b)); }}
                    #child-long {{ --a: {long_nested_var}; color: var(--a); }}
                    #nested-url {{ background-image: url(../img/hero.png); }}
                    "#
                ),
                Some(base_str.into()),
            ),
        ];

        let styles = compute_styles(&doc, &sheets, false, 800.0, 600.0, None, None);
        assert!(!styles[doc.get_element_by_id("v1").unwrap().0].vars.contains_key("--a"));
        assert!(!styles[doc.get_element_by_id("v2").unwrap().0].vars.contains_key("--a"));
        assert!(styles[doc.get_element_by_id("v3").unwrap().0].vars.contains_key("--a"));
        assert_eq!(
            styles[doc.get_element_by_id("child-v").unwrap().0].color,
            parse_color("#112233").unwrap()
        );
        assert_eq!(
            styles[doc.get_element_by_id("child-v").unwrap().0].background,
            parse_color("#445566").unwrap()
        );
        assert_eq!(
            styles[doc.get_element_by_id("child-long").unwrap().0].color,
            parse_color("#112233").unwrap()
        );
        assert_eq!(
            styles[doc.get_element_by_id("nested-url").unwrap().0].background_image,
            BackgroundImage::Url("https://example.com/assets/img/hero.png".into())
        );

        let nested_url_expr = r#"image-set(url(../img/a.png) 1x, url("../img/b)2.png") 2x, url('../img/c)3.png') 3x)"#;
        let expected_nested = r#"image-set(url("https://example.com/assets/img/a.png") 1x, url("https://example.com/assets/img/b)2.png") 2x, url("https://example.com/assets/img/c)3.png") 3x)"#;
        assert_eq!(resolve_css_urls(nested_url_expr, &base), expected_nested);
        let pad = " ".repeat(260);
        let long_nested_url = format!("{pad}{nested_url_expr}");
        assert_eq!(
            resolve_css_urls(&long_nested_url, &base),
            format!("{pad}{expected_nested}")
        );
    }

    #[test]
    fn pass10_resolve_vars_unclosed_paren_linear_time() {
        use std::time::{Duration, Instant};

        let unclosed = "var(".repeat(4_096);
        assert_eq!(unclosed.len(), MAX_CSS_VAR_LEN);
        let with_close_in_limit = format!("{})", "var(".repeat(4_095));
        assert!(with_close_in_limit.len() <= MAX_CSS_VAR_LEN);
        let with_close = format!("{unclosed})");

        let mut vars = HashMap::new();
        vars.insert("--ok".to_string(), "16px".to_string());
        vars.insert("--bad".to_string(), unclosed.clone());
        vars.insert("--chain".to_string(), "var(--b, 16px)".to_string());

        assert_eq!(resolve_vars(&unclosed, &vars, 0).as_deref(), Some(unclosed.as_str()));
        assert_eq!(resolve_vars(&with_close_in_limit, &vars, 0), None);
        assert_eq!(resolve_vars(&with_close, &vars, 0), None);
        assert_eq!(resolve_vars("var(--bad)", &vars, 0).as_deref(), Some(unclosed.as_str()));
        assert_eq!(resolve_vars("var(--chain)", &vars, 0).as_deref(), Some("16px"));
        let tail_ok = format!("{}--ok)", "var(".repeat(4_094));
        assert!(tail_ok.len() <= MAX_CSS_VAR_LEN);
        assert_eq!(
            resolve_vars(&tail_ok, &vars, 0),
            Some(format!("{}16px", "var(".repeat(4_093)))
        );

        let empty_vars = HashMap::new();
        assert_eq!(
            resolve_vars("var(--a, var(--b, 16px))", &empty_vars, 0).as_deref(),
            Some("16px")
        );
        assert_eq!(
            resolve_vars("var(--a,  var(--b,  16px ) )", &empty_vars, 0).as_deref(),
            Some("16px")
        );

        let mut html_src = String::from("<html><body>");
        for i in 0..200 {
            html_src.push_str(&format!("<div id=\"u{i}\" class=\"u\"></div>"));
        }
        html_src.push_str(
            r#"<div id="nested-fb"></div><div id="nested-b"></div><div id="nested-a"></div><div id="nested-long"></div><div id="nested-utf8"></div></body></html>"#,
        );
        let doc = html::parse_html(&html_src);

        let sheet_unclosed = parse_css(&format!("div.u {{ font-size: {unclosed}"));
        let sheet_close_in_limit =
            parse_css(&format!("div.u {{ font-size: {with_close_in_limit}"));
        let sheet_close = parse_css(&format!("div.u {{ font-size: {with_close}"));
        assert_eq!(sheet_unclosed.rules[0].1.decls[0].val, unclosed);
        assert_eq!(sheet_close_in_limit.rules[0].1.decls[0].val, with_close_in_limit);
        assert_eq!(sheet_close.rules[0].1.decls[0].val, with_close);

        let long_name = "x".repeat(260);
        let normal_sheet = parse_css(&format!(
            "body {{ font-size: 12px; }}\n\
             #nested-fb {{ font-size: var(--a, var(--b, 16px)); }}\n\
             #nested-b {{ --b: 22px; font-size: var(--a, var(--b, 16px)); }}\n\
             #nested-a {{ --a: 28px; --b: 22px; font-size: var(--a, var(--b, 16px)); }}\n\
             #nested-long {{ font-size: var(--{long_name}, var(--b, 16px)); }}\n\
             #nested-utf8 {{ font-size: var(--日本語, \u{3000}var(--b,  18px )\u{00A0}); }}"
        ));

        let started = Instant::now();
        let styles_unclosed =
            compute_styles(&doc, &[sheet_unclosed, normal_sheet], false, 800.0, 600.0, None, None);
        let styles_close_in_limit =
            compute_styles(&doc, &[sheet_close_in_limit], false, 800.0, 600.0, None, None);
        let styles_close =
            compute_styles(&doc, &[sheet_close], false, 800.0, 600.0, None, None);
        assert!(started.elapsed() < Duration::from_secs(5));

        assert_eq!(styles_unclosed[doc.get_element_by_id("u0").unwrap().0].font_size, 12.0);
        assert_eq!(styles_unclosed[doc.get_element_by_id("u199").unwrap().0].font_size, 12.0);
        assert_eq!(styles_close_in_limit[doc.get_element_by_id("u0").unwrap().0].font_size, 16.0);
        assert_eq!(styles_close[doc.get_element_by_id("u0").unwrap().0].font_size, 16.0);
        assert_eq!(styles_unclosed[doc.get_element_by_id("nested-fb").unwrap().0].font_size, 16.0);
        assert_eq!(styles_unclosed[doc.get_element_by_id("nested-b").unwrap().0].font_size, 22.0);
        assert_eq!(styles_unclosed[doc.get_element_by_id("nested-a").unwrap().0].font_size, 28.0);
        assert_eq!(styles_unclosed[doc.get_element_by_id("nested-long").unwrap().0].font_size, 16.0);
        assert_eq!(styles_unclosed[doc.get_element_by_id("nested-utf8").unwrap().0].font_size, 18.0);
    }

    #[test]
    fn pass11_gradient_nan_stop_filtered_and_var_lookup_cache_bounded() {
        use std::time::{Duration, Instant};

        let grad_doc = html::parse_html(
            r#"<html><body><div id="lin"></div><div id="rad"></div><div id="inf"></div><div id="tf"></div><img id="img" width="NaN" height="inf"></body></html>"#,
        );
        let grad_sheet = parse_css(
            r#"
            #lin { background-image: linear-gradient(red NaN%, blue); }
            #rad { background-image: radial-gradient(red nan%, blue); }
            #inf { background-image: linear-gradient(NaNdeg, red inf%, blue -inf%); }
            #tf { transform: scale(NaN) rotate(NaNdeg) matrix(NaN, 0, 0, 1, 0, 0); }
            "#,
        );
        let grad_styles = compute_styles(&grad_doc, &[grad_sheet], false, 800.0, 600.0, None, None);

        match &grad_styles[grad_doc.get_element_by_id("lin").unwrap().0].background_image {
            BackgroundImage::LinearGradient { angle_deg, stops } => {
                assert!(angle_deg.is_finite());
                assert_eq!(stops.len(), 2);
                assert_eq!(stops[0].pos, None);
                assert_eq!(stops[1].pos, None);
                let norm = crate::web::paint::normalize_gradient_stops(stops);
                assert_eq!(norm.len(), 2);
                assert_eq!(norm[0].0, 0.0);
                assert_eq!(norm[1].0, 1.0);
            }
            other => panic!("expected LinearGradient, got {other:?}"),
        }
        match &grad_styles[grad_doc.get_element_by_id("rad").unwrap().0].background_image {
            BackgroundImage::RadialGradient { stops } => {
                assert_eq!(stops.len(), 2);
                assert_eq!(stops[0].pos, None);
                assert_eq!(stops[1].pos, None);
                let norm = crate::web::paint::normalize_gradient_stops(stops);
                assert_eq!(norm.len(), 2);
                assert_eq!(norm[0].0, 0.0);
                assert_eq!(norm[1].0, 1.0);
            }
            other => panic!("expected RadialGradient, got {other:?}"),
        }
        match &grad_styles[grad_doc.get_element_by_id("inf").unwrap().0].background_image {
            BackgroundImage::LinearGradient { angle_deg, stops } => {
                assert_eq!(*angle_deg, 180.0);
                assert_eq!(stops.len(), 2);
                assert_eq!(stops[0].pos, None);
                assert_eq!(stops[1].pos, None);
                let norm = crate::web::paint::normalize_gradient_stops(stops);
                assert_eq!(norm.len(), 2);
                assert!(norm.iter().all(|(p, _, _)| p.is_finite() && (0.0..=1.0).contains(p)));
            }
            other => panic!("expected LinearGradient, got {other:?}"),
        }
        assert_eq!(
            grad_styles[grad_doc.get_element_by_id("tf").unwrap().0].transform,
            vec![TransformOp::Scale(1.0, 1.0)]
        );
        let img_st = &grad_styles[grad_doc.get_element_by_id("img").unwrap().0];
        assert_eq!(img_st.width, SizeVal::Auto);
        assert_eq!(img_st.height, SizeVal::Auto);
        assert_eq!(parse_color("rgb(NaN, 0, 0)"), None);
        assert_eq!(parse_color("rgba(0, 0, 0, NaN)"), None);
        assert_eq!(parse_color("hsl(NaN, 50%, 50%)"), None);
        assert_eq!(parse_color("hsl(120, NaN%, 50%)"), None);

        let bad_var = format!("var(--x){}", "()".repeat(8_187));
        let bad_var_long = format!("var(--{}){}", "x".repeat(300), "()".repeat(8_000));
        let trigger = "var(--a,)".repeat(1_820);
        let nested_closed = format!("{}1px{}", "var(--x, ".repeat(1_000), ")".repeat(1_000));
        assert!(bad_var.len() <= MAX_CSS_VAR_LEN);
        assert!(bad_var_long.len() <= MAX_CSS_VAR_LEN);
        assert!(trigger.len() <= MAX_CSS_VAR_LEN);
        assert!(nested_closed.len() <= MAX_CSS_VAR_LEN);

        let mut html_src = String::from("<html><body>");
        for i in 0..200 {
            html_src.push_str(&format!("<div id=\"u{i}\" class=\"u\"></div>"));
        }
        html_src.push_str("</body></html>");
        let doc = html::parse_html(&html_src);
        let sheet_amp = parse_css(&format!(
            "body {{ font-size: 12px; }} div.u {{ --a: {bad_var}; font-size: {trigger}; }}"
        ));
        let sheet_long = parse_css(&format!(
            "body {{ font-size: 12px; }} div.u {{ --a: {bad_var_long}; font-size: {trigger}; }}"
        ));
        let sheet_nested = parse_css(&format!(
            "body {{ font-size: 12px; }} div.u {{ font-size: {nested_closed}; }}"
        ));

        let started = Instant::now();
        let styles_amp = compute_styles(&doc, &[sheet_amp], false, 800.0, 600.0, None, None);
        let styles_long = compute_styles(&doc, &[sheet_long], false, 800.0, 600.0, None, None);
        let styles_nested = compute_styles(&doc, &[sheet_nested], false, 800.0, 600.0, None, None);
        let empty_vars = HashMap::new();
        assert_eq!(resolve_vars(&nested_closed, &empty_vars, 0), None);
        assert!(started.elapsed() < Duration::from_secs(5));

        assert_eq!(styles_amp[doc.get_element_by_id("u0").unwrap().0].font_size, 12.0);
        assert_eq!(styles_amp[doc.get_element_by_id("u199").unwrap().0].font_size, 12.0);
        assert_eq!(styles_long[doc.get_element_by_id("u0").unwrap().0].font_size, 12.0);
        assert_eq!(styles_nested[doc.get_element_by_id("u0").unwrap().0].font_size, 12.0);

        let mut vars = HashMap::new();
        vars.insert("--a".to_string(), "var(--b)".to_string());
        vars.insert("--b".to_string(), "var(--c, 20px)".to_string());
        assert_eq!(resolve_vars("var(--a)", &vars, 0).as_deref(), Some("20px"));
        let long_valid_nested = format!(
            "var(--{}, {}14px{})",
            "k".repeat(300),
            "var(--m, ".repeat(10),
            ")".repeat(10)
        );
        assert_eq!(resolve_vars(&long_valid_nested, &empty_vars, 0).as_deref(), Some("14px"));
    }
}
