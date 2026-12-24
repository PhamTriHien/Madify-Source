use crate::web::dom::{Document, NodeId, NodeKind};
use std::collections::HashMap;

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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeVal {
    Auto,
    Px(f32),
    Pct(f32),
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
}

#[derive(Clone, Debug)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Color,
    pub background: Color,
    pub font_size: f32,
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
    pub border_radius: f32,
    pub width: SizeVal,
    pub max_width: SizeVal,
    pub min_width: SizeVal,
    pub height: SizeVal,
    pub max_height: SizeVal,
    pub min_height: SizeVal,
    pub box_sizing_border: bool,
    pub flex_dir: FlexDirection,
    pub flex_wrap: bool,
    pub flex_grow: f32,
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
            font_size: 16.0,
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
            border_radius: 0.0,
            width: SizeVal::Auto,
            max_width: SizeVal::Auto,
            min_width: SizeVal::Auto,
            height: SizeVal::Auto,
            max_height: SizeVal::Auto,
            min_height: SizeVal::Auto,
            box_sizing_border: false,
            flex_dir: FlexDirection::Row,
            flex_wrap: false,
            flex_grow: 0.0,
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
            font_bold: parent.font_bold,
            font_italic: parent.font_italic,
            font_mono: parent.font_mono,
            font_family: parent.font_family.clone(),
            line_height: parent.line_height,
            text_align: parent.text_align,
            text_deco: parent.text_deco,
            white_space: parent.white_space,
            cursor: parent.cursor,
            vars: parent.vars.clone(),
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
    pub weight_bold: bool,
    pub italic: bool,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub selectors: Vec<String>,
    pub decls: Vec<Decl>,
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
}

pub fn parse_css(input: &str) -> CssSheet {
    parse_css_with_base(input, None)
}

pub fn parse_css_with_base(input: &str, base_url: Option<String>) -> CssSheet {
    let cleaned = strip_comments(input);
    let mut sheet = CssSheet {
        base_url,
        ..CssSheet::default()
    };
    parse_block(&cleaned, None, &mut sheet);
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

fn parse_block(src: &str, media: Option<&str>, sheet: &mut CssSheet) {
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
        if b[i] == b';' {
            i += 1;
            continue;
        }
        let header = src[head_start..i].trim();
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
            parse_block(body, Some(&combined), sheet);
        } else if header_low == "@font-face" {
            if let Some(ff) = parse_font_face(body) {
                sheet.font_faces.push(ff);
            }
        } else if header_low.starts_with("@layer") || header_low.starts_with("@supports") {
            parse_block(body, media, sheet);
        } else if header.starts_with('@') {
            continue;
        } else {
            let selectors: Vec<String> = split_top_level(header, ',')
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let decls = parse_decls(body);
            if !selectors.is_empty() && !decls.is_empty() {
                sheet.rules.push((media.map(String::from), Rule { selectors, decls }));
            }
        }
    }
}

fn parse_font_face(body: &str) -> Option<FontFaceRule> {
    let mut family = String::new();
    let mut src_urls = Vec::new();
    let mut weight_bold = false;
    let mut italic = false;
    for d in parse_decls(body) {
        match d.prop.as_str() {
            "font-family" => {
                let first = split_top_level(&d.val, ',').into_iter().next().unwrap_or("");
                family = unquote(first.trim()).to_string();
            }
            "font-weight" => {
                let wl = d.val.to_ascii_lowercase();
                weight_bold = matches!(wl.as_str(), "bold" | "bolder" | "600" | "700" | "800" | "900")
                    || wl.split_whitespace().any(|p| p.parse::<u32>().is_ok_and(|n| n >= 600));
            }
            "font-style" => {
                let sl = d.val.to_ascii_lowercase();
                italic = sl.contains("italic") || sl.contains("oblique");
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
        weight_bold,
        italic,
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
            c if c == sep_b && parens == 0 && brackets == 0 => {
                out.push(&src[start..i]);
                start = i + 1;
            }
            _ => {}
        }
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
    for i in 0..b.len() {
        if let Some(q) = quote {
            if b[i] == q && (i == 0 || b[i - 1] != b'\\') {
                quote = None;
            }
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
    }
    None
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
        [hidden] { display: none; }
        "#,
    )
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
    let mut styles = vec![ComputedStyle::default(); doc.nodes.len()];
    let ua = ua_stylesheet();
    compute_node(doc, doc.root, &ua, sheets, dark, vw, vh, hovered, focused, 16.0, &mut styles);
    styles
}

#[allow(clippy::too_many_arguments)]
fn compute_node(
    doc: &Document,
    id: NodeId,
    ua: &CssSheet,
    sheets: &[CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    root_fs: f32,
    styles: &mut [ComputedStyle],
) {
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
        let mut matched: Vec<((u8, u16, u16, u16), usize, &Decl)> = Vec::new();
        let mut order = 0usize;
        for (layer, sheet) in std::iter::once((0u8, ua)).chain(sheets.iter().map(|s| (1u8, s))) {
            for (media, rule) in &sheet.rules {
                if let Some(m) = media {
                    if !media_matches(m, dark, vw) {
                        continue;
                    }
                }
                for sel in &rule.selectors {
                    if selector_matches_pseudo(doc, id, sel, hovered, focused) {
                        let spec = specificity(sel);
                        for d in &rule.decls {
                            let weight = if d.important { 2 + layer } else { layer };
                            matched.push(((weight, spec.0, spec.1, spec.2), order, d));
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
        for ((weight, _, _, _), _, d) in &matched {
            if !d.important && *weight == 0 {
                ua_normal.push(d);
            } else if !d.important {
                after_pres.push(d);
            }
        }
        for d in inline_decls.iter().filter(|d| !d.important) {
            after_pres.push(d);
        }
        for ((weight, _, _, _), _, d) in &matched {
            if d.important && *weight == 2 {
                after_pres.push(d);
            }
        }
        for ((weight, _, _, _), _, d) in &matched {
            if d.important && *weight == 3 {
                after_pres.push(d);
            }
        }
        for d in inline_decls.iter().filter(|d| d.important) {
            after_pres.push(d);
        }

        for d in ua_normal.iter().chain(after_pres.iter()) {
            if d.prop.starts_with("--") {
                st.vars.insert(d.prop.clone(), d.val.clone());
            }
        }

        let apply_batch = |st: &mut ComputedStyle, batch: &[&Decl]| {
            for d in batch {
                if d.prop == "font-size" {
                    let resolved = resolve_vars(&d.val, &st.vars, 0).unwrap_or_default();
                    apply_decl(st, &d.prop, &resolved, &parent_style, parent_style.font_size, root_fs, vw, vh);
                }
            }
            let elem_em = st.font_size;
            for d in batch {
                if !d.prop.starts_with("--") && d.prop != "font-size" {
                    let resolved = resolve_vars(&d.val, &st.vars, 0).unwrap_or_default();
                    apply_decl(st, &d.prop, &resolved, &parent_style, elem_em, root_fs, vw, vh);
                }
            }
        };

        apply_batch(&mut st, &ua_normal);
        apply_presentational_attrs(doc, id, &mut st);
        apply_batch(&mut st, &after_pres);
    }

    let next_root_fs = if doc.elem(id).is_some_and(|e| e.tag == "html") {
        st.font_size
    } else {
        root_fs
    };
    styles[id.0] = st;

    for &child in &doc.nodes[id.0].children {
        compute_node(doc, child, ua, sheets, dark, vw, vh, hovered, focused, next_root_fs, styles);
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
        if let Some(w) = e.get_attr("width").and_then(|v| v.parse::<f32>().ok()) {
            st.width = SizeVal::Px(w);
        }
        if let Some(h) = e.get_attr("height").and_then(|v| v.parse::<f32>().ok()) {
            st.height = SizeVal::Px(h);
        }
    }
}

fn resolve_vars(val: &str, vars: &HashMap<String, String>, depth: u8) -> Option<String> {
    if depth >= 16 {
        return None;
    }
    if val.len() < 5 {
        return Some(val.to_string());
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
            if let Some(end) = find_matching_paren(&val[i + 4..]) {
                let inner = &val[i + 4..i + 4 + end];
                let (name, fallback) = split_first_top_level_comma(inner);
                let replaced = match vars.get(name.trim()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    Some(raw) => resolve_vars(raw, vars, depth + 1),
                    None => None,
                }
                .or_else(|| fallback.and_then(|fb| resolve_vars(fb.trim(), vars, depth + 1)));
                let Some(rep) = replaced else {
                    if depth > 0 {
                        return None;
                    }
                    i += 4 + end + 1;
                    changed = true;
                    continue;
                };
                out.push_str(&rep);
                i += 4 + end + 1;
                changed = true;
                continue;
            }
        }
        let ch = val[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Some(if changed { out } else { val.to_string() })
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

fn media_matches(cond: &str, dark: bool, vw: f32) -> bool {
    let low = cond.to_ascii_lowercase();
    split_top_level(&low, ',')
        .into_iter()
        .any(|group| media_group_matches(group.trim(), dark, vw))
}

fn media_group_matches(low: &str, dark: bool, vw: f32) -> bool {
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
        if !p.starts_with("not ") && p.contains("print") && !p.contains("screen") {
            return false;
        }
    }
    true
}

fn extract_media_px(low: &str, needle: &str) -> Option<f32> {
    let idx = low.find(needle)?;
    let rest = low[idx + needle.len()..].trim();
    let num_end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
    let val = rest[..num_end].parse::<f32>().ok()?;
    let unit = rest[num_end..].trim();
    if unit.starts_with("rem") || unit.starts_with("em") {
        Some(val * 16.0)
    } else {
        Some(val)
    }
}

fn selector_matches_pseudo(
    doc: &Document,
    id: NodeId,
    sel: &str,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
) -> bool {
    doc.matches_selector_with_state(id, sel, hovered, focused)
}

pub fn specificity(sel: &str) -> (u16, u16, u16) {
    let mut ids = 0u16;
    let mut classes = 0u16;
    let mut tags = 0u16;
    let b = sel.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'#' => {
                ids += 1;
                i += 1;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'_')) {
                    i += 1;
                }
            }
            b'.' | b':' => {
                classes += 1;
                i += 1;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'_')) {
                    i += 1;
                }
            }
            b'[' => {
                classes += 1;
                while i < b.len() && b[i] != b']' {
                    i += 1;
                }
                i += 1;
            }
            c if c.is_ascii_alphabetic() => {
                tags += 1;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'_')) {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    (ids, classes, tags)
}

fn is_inherited_prop(prop: &str) -> bool {
    matches!(
        prop,
        "color"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-family"
            | "line-height"
            | "text-align"
            | "text-decoration"
            | "text-decoration-line"
            | "white-space"
            | "cursor"
    )
}

fn copy_prop(st: &mut ComputedStyle, prop: &str, src: &ComputedStyle) {
    match prop {
        "display" => st.display = src.display,
        "position" => st.position = src.position,
        "top" => st.top = src.top,
        "right" => st.right = src.right,
        "bottom" => st.bottom = src.bottom,
        "left" => st.left = src.left,
        "inset" => {
            st.top = src.top;
            st.right = src.right;
            st.bottom = src.bottom;
            st.left = src.left;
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
        "background" | "background-color" => st.background = src.background,
        "font-size" => st.font_size = src.font_size,
        "font-weight" => st.font_bold = src.font_bold,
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
        }
        "border-top" => st.border_width.top = src.border_width.top,
        "border-right" => st.border_width.right = src.border_width.right,
        "border-bottom" => st.border_width.bottom = src.border_width.bottom,
        "border-left" => st.border_width.left = src.border_width.left,
        "border-color" => st.border_color = src.border_color,
        "border-radius" => st.border_radius = src.border_radius,
        "width" => st.width = src.width,
        "max-width" => st.max_width = src.max_width,
        "min-width" => st.min_width = src.min_width,
        "height" => st.height = src.height,
        "max-height" => st.max_height = src.max_height,
        "min-height" => st.min_height = src.min_height,
        "flex-direction" => st.flex_dir = src.flex_dir,
        "flex-wrap" => st.flex_wrap = src.flex_wrap,
        "flex-grow" | "flex" => st.flex_grow = src.flex_grow,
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
        "top" => st.top = parse_size(v, em, rem, vw, vh),
        "right" => st.right = parse_size(v, em, rem, vw, vh),
        "bottom" => st.bottom = parse_size(v, em, rem, vw, vh),
        "left" => st.left = parse_size(v, em, rem, vw, vh),
        "inset" => {
            let toks = split_ws_top_level(v);
            let sz = |i: usize| parse_size(toks[i], em, rem, vw, vh);
            match toks.len() {
                1 => {
                    let a = sz(0);
                    st.top = a;
                    st.right = a;
                    st.bottom = a;
                    st.left = a;
                }
                2 => {
                    let (tb, lr) = (sz(0), sz(1));
                    st.top = tb;
                    st.right = lr;
                    st.bottom = tb;
                    st.left = lr;
                }
                3 => {
                    st.top = sz(0);
                    let lr = sz(1);
                    st.right = lr;
                    st.left = lr;
                    st.bottom = sz(2);
                }
                4 => {
                    st.top = sz(0);
                    st.right = sz(1);
                    st.bottom = sz(2);
                    st.left = sz(3);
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
        "background" => {
            if vl == "none" || vl == "transparent" {
                st.background = Color::TRANSPARENT;
            } else {
                for tok in split_ws_top_level(v) {
                    if let Some(c) = parse_color_with_current(tok, st.color) {
                        st.background = c;
                        break;
                    }
                }
            }
        }
        "font-size" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.font_size = px.clamp(8.0, 96.0);
            } else if let Some(p) = v.strip_suffix('%').and_then(|s| s.parse::<f32>().ok()) {
                st.font_size = (em * p / 100.0).clamp(8.0, 96.0);
            }
        }
        "font-weight" => {
            st.font_bold = matches!(vl.as_str(), "bold" | "bolder" | "600" | "700" | "800" | "900");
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
            if let Ok(mult) = vl.parse::<f32>() {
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
            }
        }
        "border-top" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.top = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-right" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.right = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-bottom" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.bottom = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-left" => {
            let (w, c) = parse_border(v, st.color, em, rem, vw, vh);
            st.border_width.left = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-color" => {
            if let Some(c) = parse_color_with_current(v, st.color) {
                st.border_color = c;
            }
        }
        "border-radius" => {
            if let Some(px) = parse_len(split_ws_top_level(v).first().copied().unwrap_or(v), em, rem, vw, vh) {
                st.border_radius = px.max(0.0);
            }
        }
        "width" => st.width = parse_size(v, em, rem, vw, vh),
        "max-width" => st.max_width = parse_size(v, em, rem, vw, vh),
        "min-width" => st.min_width = parse_size(v, em, rem, vw, vh),
        "height" => st.height = parse_size(v, em, rem, vw, vh),
        "max-height" => st.max_height = parse_size(v, em, rem, vw, vh),
        "min-height" => st.min_height = parse_size(v, em, rem, vw, vh),
        "flex-direction" => {
            st.flex_dir = if vl.starts_with("column") {
                FlexDirection::Column
            } else {
                FlexDirection::Row
            };
        }
        "flex-wrap" => st.flex_wrap = vl.starts_with("wrap"),
        "flex-grow" => {
            if let Ok(g) = vl.parse::<f32>() {
                st.flex_grow = g.max(0.0);
            }
        }
        "flex" => {
            if let Some(first) = vl.split_whitespace().next() {
                if let Ok(g) = first.parse::<f32>() {
                    st.flex_grow = g.max(0.0);
                }
            }
        }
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
        "grid-template-columns" => st.grid_template_cols = parse_grid_tracks(v, em, rem, vw, vh),
        "grid-template-rows" => st.grid_template_rows = parse_grid_tracks(v, em, rem, vw, vh),
        "grid-auto-rows" => {
            st.grid_auto_rows = parse_grid_tracks(v, em, rem, vw, vh).into_iter().next();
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
            if let Ok(o) = vl.parse::<f32>() {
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

fn parse_overflow(vl: &str) -> Overflow {
    match vl {
        "hidden" | "clip" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" => Overflow::Auto,
        _ => Overflow::Visible,
    }
}

fn parse_grid_tracks(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Vec<GridTrack> {
    let vl = v.trim();
    if vl.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for tok in split_ws_top_level(vl) {
        let tl = tok.to_ascii_lowercase();
        if let Some(inner) = tl.strip_prefix("repeat(").and_then(|r| r.strip_suffix(')')) {
            let parts = split_top_level(inner, ',');
            if parts.len() == 2 {
                let count_s = parts[0].trim();
                let sub = parse_grid_tracks(parts[1].trim(), em, rem, vw, vh);
                if let Some(first) = sub.first() {
                    if count_s == "auto-fill" {
                        out.push(GridTrack::AutoFill(Box::new(first.clone())));
                    } else if count_s == "auto-fit" {
                        out.push(GridTrack::AutoFit(Box::new(first.clone())));
                    } else if let Ok(n) = count_s.parse::<usize>() {
                        for _ in 0..n.min(64) {
                            out.extend(sub.iter().cloned());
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
    out
}

fn parse_single_track(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> GridTrack {
    if let Some(n) = tok.strip_suffix("fr").and_then(|s| s.trim().parse::<f32>().ok()) {
        return GridTrack::Fr(n.max(0.0));
    }
    if let Some(p) = tok.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()) {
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
                let sx = args.first().and_then(|a| a.parse::<f32>().ok()).unwrap_or(1.0);
                let sy = args.get(1).and_then(|a| a.parse::<f32>().ok()).unwrap_or(sx);
                ops.push(TransformOp::Scale(sx, sy));
            }
            "scalex" => {
                let sx = args.first().and_then(|a| a.parse::<f32>().ok()).unwrap_or(1.0);
                ops.push(TransformOp::Scale(sx, 1.0));
            }
            "scaley" => {
                let sy = args.first().and_then(|a| a.parse::<f32>().ok()).unwrap_or(1.0);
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
                    if let Ok(n) = a.parse::<f32>() {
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
    if let Some(n) = t.strip_suffix("deg") {
        return n.trim().parse::<f32>().ok().map(|d| d.to_radians());
    }
    if let Some(n) = t.strip_suffix("rad") {
        return n.trim().parse::<f32>().ok();
    }
    if let Some(n) = t.strip_suffix("turn") {
        return n.trim().parse::<f32>().ok().map(|u| u * std::f32::consts::TAU);
    }
    if let Some(n) = t.strip_suffix("grad") {
        return n.trim().parse::<f32>().ok().map(|g| g * std::f32::consts::PI / 200.0);
    }
    None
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

fn parse_size(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> SizeVal {
    let vl = v.trim().to_ascii_lowercase();
    if vl == "auto" || vl == "none" {
        return SizeVal::Auto;
    }
    if let Some(p) = vl.strip_suffix('%').and_then(|s| s.parse::<f32>().ok()) {
        return SizeVal::Pct(p);
    }
    parse_len(&vl, em, rem, vw, vh).map_or(SizeVal::Auto, SizeVal::Px)
}

struct CalcParser<'a> {
    s: &'a str,
    pos: usize,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
}

impl<'a> CalcParser<'a> {
    fn skip_ws(&mut self) {
        let b = self.s.as_bytes();
        while self.pos < b.len() && b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_expr(&mut self) -> Option<f32> {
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
                    lhs += self.parse_term()?;
                }
                b'-' => {
                    self.pos += 1;
                    lhs -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f32> {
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
                    lhs *= self.parse_factor()?;
                }
                b'/' => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    if rhs.abs() < 1e-6 {
                        return None;
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_factor(&mut self) -> Option<f32> {
        self.skip_ws();
        let b = self.s.as_bytes();
        if self.pos >= b.len() {
            return None;
        }
        if self.s[self.pos..].starts_with("calc(") {
            self.pos += 5;
            let val = self.parse_expr()?;
            self.skip_ws();
            if self.s.as_bytes().get(self.pos) != Some(&b')') {
                return None;
            }
            self.pos += 1;
            return Some(val);
        }
        if b[self.pos] == b'(' {
            self.pos += 1;
            let val = self.parse_expr()?;
            self.skip_ws();
            if self.s.as_bytes().get(self.pos) != Some(&b')') {
                return None;
            }
            self.pos += 1;
            return Some(val);
        }
        let sign = if b[self.pos] == b'-' {
            self.pos += 1;
            -1.0
        } else if b[self.pos] == b'+' {
            self.pos += 1;
            1.0
        } else {
            1.0
        };
        let start = self.pos;
        while self.pos < b.len() && (b[self.pos].is_ascii_digit() || b[self.pos] == b'.') {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let num = self.s[start..self.pos].parse::<f32>().ok()? * sign;
        let ustart = self.pos;
        while self.pos < b.len() && b[self.pos].is_ascii_alphabetic() {
            self.pos += 1;
        }
        let unit = &self.s[ustart..self.pos];
        let val = match unit {
            "" | "px" => num,
            "rem" => num * self.rem,
            "em" => num * self.em,
            "pt" => num * 96.0 / 72.0,
            "vw" => num * self.vw / 100.0,
            "vh" => num * self.vh / 100.0,
            _ => return None,
        };
        Some(val)
    }
}

fn eval_calc(expr: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<f32> {
    let mut p = CalcParser { s: expr, pos: 0, em, rem, vw, vh };
    let val = p.parse_expr()?;
    p.skip_ws();
    (p.pos == expr.len()).then_some(val)
}

pub fn parse_len(s: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    if t == "0" {
        return Some(0.0);
    }
    if let Some(inner) = t.strip_prefix("calc(").and_then(|r| r.strip_suffix(')')) {
        return eval_calc(inner, em, rem, vw, vh);
    }
    if let Some(n) = t.strip_suffix("px") {
        return n.trim().parse::<f32>().ok();
    }
    if let Some(n) = t.strip_suffix("rem") {
        return n.trim().parse::<f32>().ok().map(|v| v * rem);
    }
    if let Some(n) = t.strip_suffix("em") {
        return n.trim().parse::<f32>().ok().map(|v| v * em);
    }
    if let Some(n) = t.strip_suffix("pt") {
        return n.trim().parse::<f32>().ok().map(|v| v * 96.0 / 72.0);
    }
    if let Some(n) = t.strip_suffix("vw") {
        return n.trim().parse::<f32>().ok().map(|v| v * vw / 100.0);
    }
    if let Some(n) = t.strip_suffix("vh") {
        return n.trim().parse::<f32>().ok().map(|v| v * vh / 100.0);
    }
    None
}

fn parse_color_with_current(s: &str, current: Color) -> Option<Color> {
    if s.trim().eq_ignore_ascii_case("currentcolor") {
        return Some(current);
    }
    parse_color(s)
}

fn parse_hue_deg(s: &str) -> Option<f32> {
    let t = s.trim();
    if let Some(n) = t.strip_suffix("deg") {
        return n.trim().parse::<f32>().ok();
    }
    if let Some(n) = t.strip_suffix("rad") {
        return n.trim().parse::<f32>().ok().map(|r| r.to_degrees());
    }
    if let Some(n) = t.strip_suffix("turn") {
        return n.trim().parse::<f32>().ok().map(|u| u * 360.0);
    }
    if let Some(n) = t.strip_suffix("grad") {
        return n.trim().parse::<f32>().ok().map(|g| g * 0.9);
    }
    t.parse::<f32>().ok()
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
                    Some((pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8)
                } else {
                    Some(p.parse::<f32>().ok()?.clamp(0.0, 255.0).round() as u8)
                }
            };
            let a = if let Some(ap) = parts.get(3) {
                if let Some(pct) = ap.strip_suffix('%') {
                    (pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8
                } else {
                    (ap.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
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
            let sat = parts[1].strip_suffix('%')?.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
            let lit = parts[2].strip_suffix('%')?.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
            let a = if let Some(ap) = parts.get(3) {
                if let Some(pct) = ap.strip_suffix('%') {
                    (pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8
                } else {
                    (ap.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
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
        assert!(sheet.font_faces[0].weight_bold);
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
}
