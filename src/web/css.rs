use crate::web::dom::{Document, NodeId, NodeKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    InlineBlock,
    Flex,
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
    pub line_height: f32,
    pub text_align: TextAlign,
    pub text_deco: TextDeco,
    pub white_space: WhiteSpace,
    pub margin: Edges,
    pub margin_auto_x: bool,
    pub padding: Edges,
    pub border_width: Edges,
    pub border_color: Color,
    pub border_radius: f32,
    pub width: SizeVal,
    pub max_width: SizeVal,
    pub min_width: SizeVal,
    pub height: SizeVal,
    pub flex_dir: FlexDirection,
    pub flex_wrap: bool,
    pub flex_grow: f32,
    pub justify: JustifyContent,
    pub align: AlignItems,
    pub gap: f32,
    pub cursor: CursorKind,
    pub opacity: f32,
    pub overflow_hidden: bool,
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
            line_height: 1.4,
            text_align: TextAlign::Left,
            text_deco: TextDeco::None,
            white_space: WhiteSpace::Normal,
            margin: Edges::default(),
            margin_auto_x: false,
            padding: Edges::default(),
            border_width: Edges::default(),
            border_color: Color { r: 200, g: 200, b: 200, a: 255 },
            border_radius: 0.0,
            width: SizeVal::Auto,
            max_width: SizeVal::Auto,
            min_width: SizeVal::Auto,
            height: SizeVal::Auto,
            flex_dir: FlexDirection::Row,
            flex_wrap: false,
            flex_grow: 0.0,
            justify: JustifyContent::Start,
            align: AlignItems::Stretch,
            gap: 0.0,
            cursor: CursorKind::Default,
            opacity: 1.0,
            overflow_hidden: false,
        }
    }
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
    pub rules: Vec<(Option<String>, Rule)>,
}

pub fn parse_css(input: &str) -> CssSheet {
    let cleaned = strip_comments(input);
    let mut sheet = CssSheet::default();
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
        while i < b.len() && b[i] != b'{' && b[i] != b';' {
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
        i += 1;
        while i < b.len() && depth > 0 {
            if b[i] == b'{' {
                depth += 1;
            } else if b[i] == b'}' {
                depth -= 1;
            }
            i += 1;
        }
        let body_end = if depth == 0 { i - 1 } else { i };
        let body = &src[body_start..body_end];
        if let Some(cond) = header.strip_prefix("@media") {
            let next_media = cond.trim();
            parse_block(body, Some(next_media), sheet);
        } else if header.starts_with('@') {
            continue;
        } else {
            let selectors: Vec<String> = header
                .split(',')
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

pub fn parse_decls(src: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    for part in split_decls(src) {
        let Some((prop, raw_val)) = part.split_once(':') else { continue };
        let prop = prop.trim().to_ascii_lowercase();
        let mut val = raw_val.trim();
        let mut important = false;
        if let Some(stripped) = val.strip_suffix("!important") {
            important = true;
            val = stripped.trim();
        } else if let Some(idx) = val.to_ascii_lowercase().find("!important") {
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
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut parens = 0i32;
    let mut quote: Option<u8> = None;
    let b = src.as_bytes();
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
            b';' if parens == 0 => {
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
        .unwrap_or_else(|| {
            let mut s = ComputedStyle::default();
            s.display = Display::Block;
            s.background = Color::WHITE;
            s
        });

    let mut st = ComputedStyle {
        display: Display::Inline,
        color: parent_style.color,
        background: Color::TRANSPARENT,
        font_size: parent_style.font_size,
        font_bold: parent_style.font_bold,
        font_italic: parent_style.font_italic,
        font_mono: parent_style.font_mono,
        line_height: parent_style.line_height,
        text_align: parent_style.text_align,
        text_deco: parent_style.text_deco,
        white_space: parent_style.white_space,
        cursor: parent_style.cursor,
        ..ComputedStyle::default()
    };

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
        if let Some(inline) = doc.elem(id).and_then(|e| e.get_attr("style")) {
            let decls = parse_decls(inline);
            for d in decls {
                let weight = if d.important { 5 } else { 2 };
                apply_decl(&mut st, &d.prop, &d.val, parent_style.font_size, root_fs, vw, vh);
                let _ = weight;
            }
            // Re-apply important sheet rules over non-important inline styles
            matched.sort_by_key(|(k, o, _)| (*k, *o));
            let mut non_imp = Vec::new();
            let mut imp = Vec::new();
            for item in matched {
                if item.2.important {
                    imp.push(item);
                } else {
                    non_imp.push(item);
                }
            }
            let mut fresh = ComputedStyle {
                display: Display::Inline,
                color: parent_style.color,
                background: Color::TRANSPARENT,
                font_size: parent_style.font_size,
                font_bold: parent_style.font_bold,
                font_italic: parent_style.font_italic,
                font_mono: parent_style.font_mono,
                line_height: parent_style.line_height,
                text_align: parent_style.text_align,
                text_deco: parent_style.text_deco,
                white_space: parent_style.white_space,
                cursor: parent_style.cursor,
                ..ComputedStyle::default()
            };
            for (_, _, d) in non_imp {
                apply_decl(&mut fresh, &d.prop, &d.val, parent_style.font_size, root_fs, vw, vh);
            }
            for d in parse_decls(inline) {
                if !d.important {
                    apply_decl(&mut fresh, &d.prop, &d.val, parent_style.font_size, root_fs, vw, vh);
                }
            }
            for (_, _, d) in imp {
                apply_decl(&mut fresh, &d.prop, &d.val, parent_style.font_size, root_fs, vw, vh);
            }
            for d in parse_decls(inline) {
                if d.important {
                    apply_decl(&mut fresh, &d.prop, &d.val, parent_style.font_size, root_fs, vw, vh);
                }
            }
            st = fresh;
        } else {
            matched.sort_by_key(|(k, o, _)| (*k, *o));
            for (_, _, d) in matched {
                apply_decl(&mut st, &d.prop, &d.val, parent_style.font_size, root_fs, vw, vh);
            }
        }
        apply_presentational_attrs(doc, id, &mut st);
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

fn media_matches(cond: &str, dark: bool, vw: f32) -> bool {
    let low = cond.to_ascii_lowercase();
    if low.contains("prefers-color-scheme") {
        if low.contains("dark") && !dark {
            return false;
        }
        if low.contains("light") && dark {
            return false;
        }
    }
    if let Some(px) = extract_media_px(&low, "max-width:") {
        if vw > px {
            return false;
        }
    }
    if let Some(px) = extract_media_px(&low, "min-width:") {
        if vw < px {
            return false;
        }
    }
    if low.contains("print") && !low.contains("screen") {
        return false;
    }
    true
}

fn extract_media_px(low: &str, needle: &str) -> Option<f32> {
    let idx = low.find(needle)?;
    let rest = low[idx + needle.len()..].trim();
    let num_end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
    rest[..num_end].parse::<f32>().ok()
}

fn selector_matches_pseudo(
    doc: &Document,
    id: NodeId,
    sel: &str,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
) -> bool {
    let clean = sel.trim();
    let (base, pseudo) = match clean.rfind(':') {
        Some(pos) if !clean[..pos].ends_with('[') && !clean[pos..].contains(']') && !clean[pos..].contains(' ') => {
            (&clean[..pos], Some(&clean[pos + 1..]))
        }
        _ => (clean, None),
    };
    if let Some(p) = pseudo {
        match p.to_ascii_lowercase().as_str() {
            "hover" if hovered != Some(id) => return false,
            "focus" if focused != Some(id) => return false,
            "before" | "after" | "placeholder" | "first-line" | "first-letter" => return false,
            _ => {}
        }
    }
    if base.is_empty() {
        return false;
    }
    doc.matches_selector(id, base)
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

fn apply_decl(st: &mut ComputedStyle, prop: &str, val: &str, em: f32, rem: f32, vw: f32, vh: f32) {
    let v = val.trim();
    let vl = v.to_ascii_lowercase();
    match prop {
        "display" => {
            st.display = match vl.as_str() {
                "none" => Display::None,
                "block" | "flow-root" => Display::Block,
                "inline" => Display::Inline,
                "inline-block" => Display::InlineBlock,
                "flex" | "inline-flex" => Display::Flex,
                "table" => Display::Table,
                "table-row" => Display::TableRow,
                "table-cell" => Display::TableCell,
                "list-item" => Display::ListItem,
                _ => st.display,
            };
        }
        "color" => {
            if let Some(c) = parse_color(v) {
                st.color = c;
            }
        }
        "background-color" => {
            if let Some(c) = parse_color(v) {
                st.background = c;
            }
        }
        "background" => {
            if vl == "none" || vl == "transparent" {
                st.background = Color::TRANSPARENT;
            } else {
                for tok in v.split_whitespace() {
                    if let Some(c) = parse_color(tok) {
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
            st.font_mono = vl.contains("mono") || vl.contains("consolas") || vl.contains("courier");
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
            let (edges, auto_x) = parse_shorthand_edges(v, em, rem, vw, vh);
            st.margin = edges;
            st.margin_auto_x = auto_x;
        }
        "margin-top" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.top = px;
            }
        }
        "margin-right" => {
            if vl == "auto" {
                st.margin_auto_x = true;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.right = px;
            }
        }
        "margin-bottom" => {
            if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.bottom = px;
            }
        }
        "margin-left" => {
            if vl == "auto" {
                st.margin_auto_x = true;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.left = px;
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
        "border" => {
            let (w, c) = parse_border(v, em, rem, vw, vh);
            st.border_width = Edges { top: w, right: w, bottom: w, left: w };
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-top" => {
            let (w, c) = parse_border(v, em, rem, vw, vh);
            st.border_width.top = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-right" => {
            let (w, c) = parse_border(v, em, rem, vw, vh);
            st.border_width.right = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-bottom" => {
            let (w, c) = parse_border(v, em, rem, vw, vh);
            st.border_width.bottom = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-left" => {
            let (w, c) = parse_border(v, em, rem, vw, vh);
            st.border_width.left = w;
            if let Some(col) = c {
                st.border_color = col;
            }
        }
        "border-color" => {
            if let Some(c) = parse_color(v) {
                st.border_color = c;
            }
        }
        "border-radius" => {
            if let Some(px) = parse_len(v.split_whitespace().next().unwrap_or(v), em, rem, vw, vh) {
                st.border_radius = px.max(0.0);
            }
        }
        "width" => st.width = parse_size(v, em, rem, vw, vh),
        "max-width" => st.max_width = parse_size(v, em, rem, vw, vh),
        "min-width" => st.min_width = parse_size(v, em, rem, vw, vh),
        "height" => st.height = parse_size(v, em, rem, vw, vh),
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
        "align-items" => {
            st.align = match vl.as_str() {
                "center" => AlignItems::Center,
                "flex-start" | "start" => AlignItems::Start,
                "flex-end" | "end" => AlignItems::End,
                _ => AlignItems::Stretch,
            };
        }
        "gap" | "column-gap" | "row-gap" => {
            if let Some(px) = parse_len(v.split_whitespace().next().unwrap_or(v), em, rem, vw, vh) {
                st.gap = px.max(0.0);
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
        "overflow" => st.overflow_hidden = vl == "hidden" || vl == "clip",
        _ => {}
    }
}

fn parse_border(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> (f32, Option<Color>) {
    if v.eq_ignore_ascii_case("none") || v == "0" {
        return (0.0, None);
    }
    let mut width = 0.0f32;
    let mut color = None;
    for tok in v.split_whitespace() {
        if let Some(px) = parse_len(tok, em, rem, vw, vh) {
            width = px.max(0.0);
        } else if let Some(c) = parse_color(tok) {
            color = Some(c);
        }
    }
    (width, color)
}

fn parse_shorthand_edges(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> (Edges, bool) {
    let toks: Vec<&str> = v.split_whitespace().collect();
    let val = |idx: usize| -> f32 {
        let t = toks[idx];
        if t.eq_ignore_ascii_case("auto") {
            0.0
        } else {
            parse_len(t, em, rem, vw, vh).unwrap_or(0.0)
        }
    };
    let auto_x = match toks.len() {
        1 => toks[0].eq_ignore_ascii_case("auto"),
        2 | 3 => toks[1].eq_ignore_ascii_case("auto"),
        4 => toks[1].eq_ignore_ascii_case("auto") && toks[3].eq_ignore_ascii_case("auto"),
        _ => false,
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
    (edges, auto_x)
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

pub fn parse_len(s: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    if t == "0" {
        return Some(0.0);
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
        let parts: Vec<&str> = inner.split([',', '/']).map(str::trim).filter(|p| !p.is_empty()).collect();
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
}
