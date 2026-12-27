use crate::web::dom::{
    compile_selector_list, compile_selector_list_with_raw, CompiledSelector, Document, ElemData,
    MatchState, NodeId, NodeKind, SelectorKey, SimpleCompound, StyleInval, DIRTY_CHILD_STYLE,
    DIRTY_STYLE, DIRTY_SUBTREE_STYLE, SEL_FLAG_EMPTY, SEL_FLAG_HAS, SEL_FLAG_HOST,
    SEL_FLAG_POSITIONAL, SEL_FLAG_SIBLING,
};
use crate::web::url::ParsedUrl;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

const MAX_CSS_DEPTH: usize = 64;
const MAX_GRID_TRACKS: usize = 512;
const MAX_GRID_LINE_NAMES: usize = MAX_GRID_TRACKS * 4;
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

fn str_contains_cq_unit(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 4 {
        return false;
    }
    let mut i = 1usize;
    while i + 2 < b.len() {
        if (b[i] == b'c' || b[i] == b'C')
            && (b[i + 1] == b'q' || b[i + 1] == b'Q')
            && b[i - 1].is_ascii_digit()
        {
            let rest = &b[i + 2..];
            let unit_end = if rest.len() >= 3
                && (rest[..3].eq_ignore_ascii_case(b"min")
                    || rest[..3].eq_ignore_ascii_case(b"max"))
            {
                Some(i + 5)
            } else if matches!(
                rest[0],
                b'w' | b'W' | b'h' | b'H' | b'i' | b'I' | b'b' | b'B'
            ) {
                Some(i + 3)
            } else {
                None
            };
            if let Some(end) = unit_end {
                let boundary = match b.get(end) {
                    Some(&ch) => !ch.is_ascii_alphanumeric() && ch != b'_',
                    None => true,
                };
                if boundary {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    TableRow,
    TableCell,
    ListItem,
    Contents,
    None,
}

impl Display {
    pub fn is_flex(self) -> bool {
        matches!(self, Self::Flex | Self::InlineFlex)
    }

    pub fn is_grid(self) -> bool {
        matches!(self, Self::Grid | Self::InlineGrid)
    }

    pub fn is_inline_level(self) -> bool {
        matches!(self, Self::Inline | Self::InlineBlock | Self::InlineFlex | Self::InlineGrid)
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WhiteSpace {
    Normal,
    Pre,
    PreWrap,
    PreLine,
    NoWrap,
}

impl WhiteSpace {
    #[inline]
    pub fn preserves_newlines(self) -> bool {
        matches!(self, Self::Pre | Self::PreWrap | Self::PreLine)
    }

    #[inline]
    pub fn preserves_spaces(self) -> bool {
        matches!(self, Self::Pre | Self::PreWrap)
    }

    #[inline]
    pub fn allows_wrap(self) -> bool {
        matches!(self, Self::Normal | Self::PreWrap | Self::PreLine)
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ContainerType {
    #[default]
    Normal,
    InlineSize,
    Size,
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
    MinContent,
    MaxContent,
    MinMax(Box<GridTrack>, Box<GridTrack>),
    AutoFill(Box<GridTrack>),
    AutoFit(Box<GridTrack>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GridLine {
    #[default]
    Auto,
    Line(i32),
    Named(String, Option<i32>),
    Span(u32, Option<String>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GridPlacement {
    pub start: GridLine,
    pub end: GridLine,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TransformOp {
    Translate(SizeVal, SizeVal),
    Scale(f32, f32),
    Rotate(f32),
    Skew(f32, f32),
    Matrix([f32; 6]),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FilterOp {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    HueRotate(f32),
    DropShadow { dx: f32, dy: f32, blur: f32, color: Color },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    #[inline]
    pub fn is_zero(self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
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

const CSS_VARS_MAP_THRESHOLD: usize = 24;

#[derive(Clone, Debug)]
enum CssVarsLocal {
    Small(Vec<(String, Option<String>)>),
    Map(HashMap<String, Option<String>>),
}

impl CssVarsLocal {
    fn get_key_value(&self, k: &str) -> Option<(&String, Option<&String>)> {
        match self {
            Self::Small(entries) => entries
                .iter()
                .find(|(key, _)| key.as_str() == k)
                .map(|(key, val)| (key, val.as_ref())),
            Self::Map(map) => map.get_key_value(k).map(|(key, val)| (key, val.as_ref())),
        }
    }

    fn set(&mut self, k: String, v: Option<String>) {
        match self {
            Self::Small(entries) => {
                if let Some((_, slot)) = entries.iter_mut().find(|(key, _)| key.as_str() == k.as_str()) {
                    *slot = v;
                    return;
                }
                if entries.len() >= CSS_VARS_MAP_THRESHOLD {
                    let mut map = HashMap::with_capacity(entries.len() + 1);
                    for (ek, ev) in entries.drain(..) {
                        map.insert(ek, ev);
                    }
                    map.insert(k, v);
                    *self = Self::Map(map);
                } else {
                    entries.push((k, v));
                }
            }
            Self::Map(map) => {
                map.insert(k, v);
            }
        }
    }

    fn remove_physical(&mut self, k: &str) {
        match self {
            Self::Small(entries) => {
                if let Some(idx) = entries.iter().position(|(key, _)| key.as_str() == k) {
                    entries.swap_remove(idx);
                }
            }
            Self::Map(map) => {
                map.remove(k);
            }
        }
    }

    #[allow(dead_code)]
    fn has_any_some(&self) -> bool {
        match self {
            Self::Small(entries) => entries.iter().any(|(_, v)| v.is_some()),
            Self::Map(map) => map.values().any(Option::is_some),
        }
    }
}

#[derive(Clone, Debug)]
struct CssVarsNode {
    parent: Option<Rc<CssVarsNode>>,
    local: CssVarsLocal,
    has_cq_unit: bool,
}

impl Drop for CssVarsNode {
    fn drop(&mut self) {
        let mut cur = self.parent.take();
        while let Some(rc) = cur {
            let Ok(mut node) = Rc::try_unwrap(rc) else {
                break;
            };
            cur = node.parent.take();
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CssVars(Option<Rc<CssVarsNode>>);

impl<'a> IntoIterator for &'a CssVars {
    type Item = (&'a String, &'a String);
    type IntoIter = std::vec::IntoIter<(&'a String, &'a String)>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl CssVars {
    pub fn get_key_value(&self, k: &str) -> Option<(&String, &String)> {
        let mut cur = self.0.as_deref();
        while let Some(node) = cur {
            if let Some((key, val_opt)) = node.local.get_key_value(k) {
                return val_opt.map(|v| (key, v));
            }
            cur = node.parent.as_deref();
        }
        None
    }

    pub fn get(&self, k: &str) -> Option<&String> {
        self.get_key_value(k).map(|(_, v)| v)
    }

    #[allow(dead_code)]
    pub fn contains_key(&self, k: &str) -> bool {
        self.get(k).is_some()
    }

    #[inline]
    pub fn has_cq_unit(&self) -> bool {
        self.0.as_deref().is_some_and(|n| n.has_cq_unit)
    }

    pub fn insert(&mut self, k: String, v: String) -> Option<String> {
        let prev = match self.get(&k) {
            Some(existing) if existing.as_str() == v.as_str() => return Some(v),
            Some(existing) => Some(existing.clone()),
            None => None,
        };
        let val_has_cq = str_contains_cq_unit(&v);
        if let Some(node) = self.0.as_mut().and_then(Rc::get_mut) {
            if val_has_cq {
                node.has_cq_unit = true;
            }
            node.local.set(k, Some(v));
            return prev;
        }
        let parent_has_cq = self.has_cq_unit();
        let parent = self.0.take();
        self.0 = Some(Rc::new(CssVarsNode {
            parent,
            local: CssVarsLocal::Small(vec![(k, Some(v))]),
            has_cq_unit: parent_has_cq || val_has_cq,
        }));
        prev
    }

    pub fn remove(&mut self, k: &str) -> Option<String> {
        let prev = self.get(k).cloned()?;
        if let Some(node) = self.0.as_mut().and_then(Rc::get_mut) {
            if node.parent.is_none() {
                node.local.remove_physical(k);
            } else {
                node.local.set(k.to_string(), None);
            }
            return Some(prev);
        }
        let parent_has_cq = self.has_cq_unit();
        let parent = self.0.take();
        self.0 = Some(Rc::new(CssVarsNode {
            parent,
            local: CssVarsLocal::Small(vec![(k.to_string(), None)]),
            has_cq_unit: parent_has_cq,
        }));
        Some(prev)
    }

    fn collect_entries(&self) -> Vec<(&String, &String)> {
        let Some(head) = self.0.as_deref() else {
            return Vec::new();
        };
        if head.parent.is_none() {
            return match &head.local {
                CssVarsLocal::Small(entries) => entries
                    .iter()
                    .filter_map(|(k, v)| v.as_ref().map(|val| (k, val)))
                    .collect(),
                CssVarsLocal::Map(map) => map
                    .iter()
                    .filter_map(|(k, v)| v.as_ref().map(|val| (k, val)))
                    .collect(),
            };
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut out: Vec<(&String, &String)> = Vec::new();
        let mut cur = Some(head);
        while let Some(node) = cur {
            match &node.local {
                CssVarsLocal::Small(entries) => {
                    for (k, v) in entries {
                        if seen.insert(k.as_str()) {
                            if let Some(val) = v {
                                out.push((k, val));
                            }
                        }
                    }
                }
                CssVarsLocal::Map(map) => {
                    for (k, v) in map {
                        if seen.insert(k.as_str()) {
                            if let Some(val) = v {
                                out.push((k, val));
                            }
                        }
                    }
                }
            }
            cur = node.parent.as_deref();
        }
        out
    }

    pub fn iter(&self) -> std::vec::IntoIter<(&String, &String)> {
        self.collect_entries().into_iter()
    }

    #[allow(dead_code)]
    pub fn values(&self) -> impl Iterator<Item = &String> {
        self.iter().map(|(_, v)| v)
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        let Some(head) = self.0.as_deref() else {
            return 0;
        };
        if head.parent.is_none() {
            return match &head.local {
                CssVarsLocal::Small(entries) => entries.iter().filter(|(_, v)| v.is_some()).count(),
                CssVarsLocal::Map(map) => map.values().filter(|v| v.is_some()).count(),
            };
        }
        self.collect_entries().len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        let Some(head) = self.0.as_deref() else {
            return true;
        };
        if head.parent.is_none() {
            return !head.local.has_any_some();
        }
        self.collect_entries().is_empty()
    }

    #[allow(dead_code)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ColorScheme {
    #[default]
    Normal,
    Light,
    Dark,
    LightDark,
}

impl ColorScheme {
    #[inline]
    pub fn is_dark(self, page_dark: bool) -> bool {
        match self {
            Self::Dark => true,
            Self::Light => false,
            Self::Normal | Self::LightDark => page_dark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CssCornerRadius {
    Px(f32),
    Pct(f32),
}

impl Default for CssCornerRadius {
    #[inline]
    fn default() -> Self {
        Self::Px(0.0)
    }
}

impl CssCornerRadius {
    #[inline]
    pub fn resolve(self, dim: f32) -> f32 {
        match self {
            Self::Px(px) => px.max(0.0),
            Self::Pct(pct) => (dim * pct / 100.0).max(0.0),
        }
    }

    #[inline]
    pub fn approx_eq(self, other: Self) -> bool {
        match (self, other) {
            (Self::Px(a), Self::Px(b)) | (Self::Pct(a), Self::Pct(b)) => (a - b).abs() <= 1e-4,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StyleRareData {
    pub background_image: BackgroundImage,
    pub mask_image: Option<String>,
    pub box_shadows: Vec<BoxShadow>,
    pub content: Option<String>,
    pub background_size: BgSize,
    pub bg_pos_x: BgPos,
    pub bg_pos_y: BgPos,
    pub svg_fill: Option<String>,
    pub svg_stroke: Option<String>,
    pub width_calc: Option<CalcExpr>,
    pub max_width_calc: Option<CalcExpr>,
    pub min_width_calc: Option<CalcExpr>,
    pub height_calc: Option<CalcExpr>,
    pub max_height_calc: Option<CalcExpr>,
    pub min_height_calc: Option<CalcExpr>,
    pub flex_basis_calc: Option<CalcExpr>,
    pub grid_template_cols: Vec<GridTrack>,
    pub grid_template_rows: Vec<GridTrack>,
    pub grid_col_line_names: Vec<(String, usize)>,
    pub grid_row_line_names: Vec<(String, usize)>,
    pub grid_template_areas: Vec<(String, usize, usize, usize, usize)>,
    pub grid_auto_rows: Option<GridTrack>,
    pub grid_col: GridPlacement,
    pub grid_row: GridPlacement,
    pub top_calc: Option<CalcExpr>,
    pub right_calc: Option<CalcExpr>,
    pub bottom_calc: Option<CalcExpr>,
    pub left_calc: Option<CalcExpr>,
    pub transform: Vec<TransformOp>,
    pub filters: Vec<FilterOp>,
    pub container_name: Option<String>,
}

impl Default for StyleRareData {
    fn default() -> Self {
        Self {
            background_image: BackgroundImage::None,
            mask_image: None,
            box_shadows: Vec::new(),
            content: None,
            background_size: BgSize::Auto,
            bg_pos_x: BgPos::Pct(0.0),
            bg_pos_y: BgPos::Pct(0.0),
            svg_fill: None,
            svg_stroke: None,
            width_calc: None,
            max_width_calc: None,
            min_width_calc: None,
            height_calc: None,
            max_height_calc: None,
            min_height_calc: None,
            flex_basis_calc: None,
            grid_template_cols: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_col_line_names: Vec::new(),
            grid_row_line_names: Vec::new(),
            grid_template_areas: Vec::new(),
            grid_auto_rows: None,
            grid_col: GridPlacement::default(),
            grid_row: GridPlacement::default(),
            top_calc: None,
            right_calc: None,
            bottom_calc: None,
            left_calc: None,
            transform: Vec::new(),
            filters: Vec::new(),
            container_name: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Color,
    pub color_scheme: ColorScheme,
    pub background: Color,
    pub has_mask_image: bool,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_bold: bool,
    pub font_italic: bool,
    pub font_mono: bool,
    pub font_family: Arc<[String]>,
    pub line_height: f32,
    pub text_align: TextAlign,
    pub text_deco: TextDeco,
    pub white_space: WhiteSpace,
    pub margin: Edges,
    pub margin_auto_x: bool,
    pub margin_auto_left: bool,
    pub margin_auto_right: bool,
    pub list_style_none: bool,
    pub vars: CssVars,
    pub padding: Edges,
    pub padding_pct: Edges,
    pub border_width: Edges,
    pub border_color: Color,
    pub border_colors: [Color; 4],
    pub border_radii: [CssCornerRadius; 4],
    pub visibility: Visibility,
    pub object_fit: ObjectFit,
    pub text_overflow_ellipsis: bool,
    pub aspect_ratio: Option<f32>,
    pub background_repeat: BgRepeat,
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
    pub flex_shrink: f32,
    pub flex_basis: SizeVal,
    pub order: i32,
    pub justify: JustifyContent,
    pub align: AlignItems,
    pub justify_items: AlignItems,
    pub justify_self: Option<AlignItems>,
    pub align_self: Option<AlignItems>,
    pub row_gap: f32,
    pub col_gap: f32,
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
    pub transform_origin: (SizeVal, SizeVal),
    pub line_clamp: u16,
    pub(crate) line_clamp_standard: bool,
    pub webkit_box: bool,
    pub webkit_box_vertical: bool,
    pub border_collapse: bool,
    pub border_spacing_x: f32,
    pub border_spacing_y: f32,
    pub container_type: ContainerType,
    pub uses_container_units: bool,
    pub placeholder_color: Option<Color>,
    pub placeholder_opacity: f32,
    pub placeholder_visibility: Visibility,
    pub rare: Option<Box<StyleRareData>>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            color: Color::BLACK,
            color_scheme: ColorScheme::Normal,
            background: Color::TRANSPARENT,
            has_mask_image: false,
            font_size: 16.0,
            font_weight: 400,
            font_bold: false,
            font_italic: false,
            font_mono: false,
            font_family: Arc::from([]),
            line_height: 1.4,
            text_align: TextAlign::Left,
            text_deco: TextDeco::None,
            white_space: WhiteSpace::Normal,
            margin: Edges::default(),
            margin_auto_x: false,
            margin_auto_left: false,
            margin_auto_right: false,
            list_style_none: false,
            vars: CssVars::default(),
            padding: Edges::default(),
            padding_pct: Edges::default(),
            border_width: Edges::default(),
            border_color: Color { r: 200, g: 200, b: 200, a: 255 },
            border_colors: [Color::TRANSPARENT; 4],
            border_radii: [CssCornerRadius::Px(0.0); 4],
            visibility: Visibility::Visible,
            object_fit: ObjectFit::Fill,
            text_overflow_ellipsis: false,
            aspect_ratio: None,
            background_repeat: BgRepeat::Repeat,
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
            flex_shrink: 1.0,
            flex_basis: SizeVal::Auto,
            order: 0,
            justify: JustifyContent::Start,
            align: AlignItems::Stretch,
            justify_items: AlignItems::Stretch,
            justify_self: None,
            align_self: None,
            row_gap: 0.0,
            col_gap: 0.0,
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
            transform_origin: (SizeVal::Pct(50.0), SizeVal::Pct(50.0)),
            line_clamp: 0,
            line_clamp_standard: false,
            webkit_box: false,
            webkit_box_vertical: false,
            border_collapse: false,
            border_spacing_x: 0.0,
            border_spacing_y: 0.0,
            container_type: ContainerType::Normal,
            uses_container_units: false,
            placeholder_color: None,
            placeholder_opacity: 1.0,
            placeholder_visibility: Visibility::Visible,
            rare: None,
        }
    }
}

impl ComputedStyle {
    #[inline]
    pub fn rare_mut(&mut self) -> &mut StyleRareData {
        self.rare.get_or_insert_with(Default::default)
    }

    #[inline]
    pub fn background_image(&self) -> &BackgroundImage {
        self.rare.as_deref().map_or(&BackgroundImage::None, |r| &r.background_image)
    }

    #[inline]
    pub fn background_size(&self) -> BgSize {
        self.rare.as_deref().map_or(BgSize::Auto, |r| r.background_size)
    }

    #[inline]
    pub fn bg_pos_x(&self) -> BgPos {
        self.rare.as_deref().map_or(BgPos::Pct(0.0), |r| r.bg_pos_x)
    }

    #[inline]
    pub fn bg_pos_y(&self) -> BgPos {
        self.rare.as_deref().map_or(BgPos::Pct(0.0), |r| r.bg_pos_y)
    }

    #[inline]
    pub fn mask_image(&self) -> Option<&str> {
        self.rare.as_deref().and_then(|r| r.mask_image.as_deref())
    }

    #[inline]
    pub fn content(&self) -> Option<&str> {
        self.rare.as_deref().and_then(|r| r.content.as_deref())
    }

    #[inline]
    pub fn svg_fill(&self) -> Option<&str> {
        self.rare.as_deref().and_then(|r| r.svg_fill.as_deref())
    }

    #[inline]
    pub fn svg_stroke(&self) -> Option<&str> {
        self.rare.as_deref().and_then(|r| r.svg_stroke.as_deref())
    }

    #[inline]
    pub fn container_name(&self) -> Option<&str> {
        self.rare.as_deref().and_then(|r| r.container_name.as_deref())
    }

    #[inline]
    pub fn box_shadows(&self) -> &[BoxShadow] {
        self.rare.as_deref().map_or(&[], |r| r.box_shadows.as_slice())
    }

    #[inline]
    pub fn transform(&self) -> &[TransformOp] {
        self.rare.as_deref().map_or(&[], |r| r.transform.as_slice())
    }

    #[inline]
    pub fn filters(&self) -> &[FilterOp] {
        self.rare.as_deref().map_or(&[], |r| r.filters.as_slice())
    }

    #[inline]
    pub fn width_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.width_calc.as_ref())
    }

    #[inline]
    pub fn max_width_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.max_width_calc.as_ref())
    }

    #[inline]
    pub fn min_width_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.min_width_calc.as_ref())
    }

    #[inline]
    pub fn height_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.height_calc.as_ref())
    }

    #[inline]
    pub fn max_height_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.max_height_calc.as_ref())
    }

    #[inline]
    pub fn min_height_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.min_height_calc.as_ref())
    }

    #[inline]
    pub fn flex_basis_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.flex_basis_calc.as_ref())
    }

    #[inline]
    pub fn top_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.top_calc.as_ref())
    }

    #[inline]
    pub fn right_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.right_calc.as_ref())
    }

    #[inline]
    pub fn bottom_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.bottom_calc.as_ref())
    }

    #[inline]
    pub fn left_calc(&self) -> Option<&CalcExpr> {
        self.rare.as_deref().and_then(|r| r.left_calc.as_ref())
    }

    #[inline]
    pub fn grid_template_cols(&self) -> &[GridTrack] {
        self.rare.as_deref().map_or(&[], |r| r.grid_template_cols.as_slice())
    }

    #[inline]
    pub fn grid_template_rows(&self) -> &[GridTrack] {
        self.rare.as_deref().map_or(&[], |r| r.grid_template_rows.as_slice())
    }

    #[inline]
    pub fn grid_col_line_names(&self) -> &[(String, usize)] {
        self.rare.as_deref().map_or(&[], |r| r.grid_col_line_names.as_slice())
    }

    #[inline]
    pub fn grid_row_line_names(&self) -> &[(String, usize)] {
        self.rare.as_deref().map_or(&[], |r| r.grid_row_line_names.as_slice())
    }

    #[inline]
    pub fn grid_template_areas(&self) -> &[(String, usize, usize, usize, usize)] {
        self.rare.as_deref().map_or(&[], |r| r.grid_template_areas.as_slice())
    }

    #[inline]
    pub fn grid_auto_rows(&self) -> Option<&GridTrack> {
        self.rare.as_deref().and_then(|r| r.grid_auto_rows.as_ref())
    }

    #[inline]
    pub fn grid_col(&self) -> Option<&GridPlacement> {
        self.rare.as_deref().map(|r| &r.grid_col)
    }

    #[inline]
    pub fn grid_row(&self) -> Option<&GridPlacement> {
        self.rare.as_deref().map(|r| &r.grid_row)
    }

    #[inline]
    pub fn resolve_border_radii(&self, w: f32, h: f32) -> [f32; 4] {
        let w = w.max(0.0);
        let h = h.max(0.0);
        let basis = w.min(h);
        let mut r = [
            self.border_radii[0].resolve(basis),
            self.border_radii[1].resolve(basis),
            self.border_radii[2].resolve(basis),
            self.border_radii[3].resolve(basis),
        ];
        let mut f = 1.0f32;
        let top = r[0] + r[1];
        if top > 0.0 {
            f = f.min(w / top);
        }
        let right = r[1] + r[2];
        if right > 0.0 {
            f = f.min(h / right);
        }
        let bottom = r[2] + r[3];
        if bottom > 0.0 {
            f = f.min(w / bottom);
        }
        let left = r[3] + r[0];
        if left > 0.0 {
            f = f.min(h / left);
        }
        if f < 1.0 {
            for v in &mut r {
                *v *= f;
            }
        }
        r
    }

    pub fn inherit_from(parent: &Self) -> Self {
        let rare = parent.rare.as_deref().and_then(|pr| {
            if pr.svg_fill.is_some() || pr.svg_stroke.is_some() {
                Some(Box::new(StyleRareData {
                    svg_fill: pr.svg_fill.clone(),
                    svg_stroke: pr.svg_stroke.clone(),
                    ..StyleRareData::default()
                }))
            } else {
                None
            }
        });
        Self {
            color: parent.color,
            color_scheme: parent.color_scheme,
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            font_bold: parent.font_bold,
            font_italic: parent.font_italic,
            font_mono: parent.font_mono,
            font_family: Arc::clone(&parent.font_family),
            line_height: parent.line_height,
            text_align: parent.text_align,
            text_deco: parent.text_deco,
            white_space: parent.white_space,
            visibility: parent.visibility,
            cursor: parent.cursor,
            list_style_none: parent.list_style_none,
            border_collapse: parent.border_collapse,
            border_spacing_x: parent.border_spacing_x,
            border_spacing_y: parent.border_spacing_y,
            vars: parent.vars.clone(),
            rare,
            ..Self::default()
        }
    }

    pub fn clips_overflow(&self) -> bool {
        self.overflow_x != Overflow::Visible || self.overflow_y != Overflow::Visible
    }

    pub fn is_stacking_context(&self) -> bool {
        (self.position != Position::Static && self.z_index.is_some())
            || self.opacity < 0.999
            || !self.transform().is_empty()
            || !self.filters().is_empty()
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

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CssLen {
    Px(f32),
    Em(f32),
    Rem(f32),
    Ch(f32),
    Ex(f32),
    Vw(f32),
    Vh(f32),
    Vmin(f32),
    Vmax(f32),
    Cqw(f32),
    Cqh(f32),
    Cqmin(f32),
    Cqmax(f32),
}

impl CssLen {
    #[inline]
    pub fn resolve(self, em: f32, rem: f32, vw: f32, vh: f32, cw: f32, ch: f32) -> f32 {
        let v = match self {
            Self::Px(n) => n,
            Self::Em(n) => n * em,
            Self::Rem(n) => n * rem,
            Self::Ch(n) | Self::Ex(n) => n * 0.5 * em,
            Self::Vw(n) => n * vw / 100.0,
            Self::Vh(n) => n * vh / 100.0,
            Self::Vmin(n) => n * vw.min(vh) / 100.0,
            Self::Vmax(n) => n * vw.max(vh) / 100.0,
            Self::Cqw(n) => {
                mark_cq_unit_read();
                n * cw / 100.0
            }
            Self::Cqh(n) => {
                mark_cq_unit_read();
                n * ch / 100.0
            }
            Self::Cqmin(n) => {
                mark_cq_unit_read();
                n * cw.min(ch) / 100.0
            }
            Self::Cqmax(n) => {
                mark_cq_unit_read();
                n * cw.max(ch) / 100.0
            }
        };
        if v.is_finite() { v } else { 0.0 }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CssSize {
    Auto,
    Pct(f32),
    Len(CssLen),
}

impl CssSize {
    #[inline]
    pub fn resolve(self, em: f32, rem: f32, vw: f32, vh: f32, cw: f32, ch: f32) -> SizeVal {
        match self {
            Self::Auto => SizeVal::Auto,
            Self::Pct(p) => SizeVal::Pct(p),
            Self::Len(l) => SizeVal::Px(l.resolve(em, rem, vw, vh, cw, ch)),
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParsedColor {
    Static(Color),
    CurrentColor,
    LightDark(Color, Color),
}

impl ParsedColor {
    #[inline]
    pub fn resolve(self, current: Color, dark: bool) -> Color {
        match self {
            Self::Static(c) => c,
            Self::CurrentColor => current,
            Self::LightDark(light, dark_c) => if dark { dark_c } else { light },
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssWideKw {
    Inherit,
    Initial,
    Unset,
    Revert,
    RevertLayer,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub enum ParsedDecl {
    Raw,
    CssWide(CssWideKw),
    Display(Display),
    WebkitBoxDisplay(Display),
    Position(Position),
    Float(Float),
    Clear(Clear),
    Overflow(Overflow, Overflow),
    OverflowX(Overflow),
    OverflowY(Overflow),
    Visibility(Visibility),
    ObjectFit(ObjectFit),
    TextOverflowEllipsis(bool),
    BoxSizingBorder(bool),
    FlexDirection(FlexDirection),
    FlexWrap(bool),
    JustifyContent(JustifyContent),
    AlignItems(AlignItems),
    AlignSelf(Option<AlignItems>),
    TextAlign(TextAlign),
    TextDeco(TextDeco),
    WhiteSpace(WhiteSpace),
    ListStyleNone(bool),
    FontItalic(bool),
    FontWeight(u16),
    Cursor(CursorKind),
    BgRepeat(BgRepeat),
    ZIndex(Option<i32>),
    Opacity(f32),
    FlexGrow(f32),
    FlexShrink(f32),
    Order(i32),
    AspectRatio(Option<f32>),
    LineHeightNum(f32),
    LineHeightLen(CssLen),
    Color(ParsedColor),
    ColorScheme(ColorScheme),
    BgColor(ParsedColor),
    BorderColor(ParsedColor),
    Fill(ParsedColor),
    Stroke(ParsedColor),
    FontSize(CssLen),
    FontFamily(Arc<[String]>, bool),
    Width(CssSize),
    Height(CssSize),
    MinWidth(CssSize),
    MaxWidth(CssSize),
    MinHeight(CssSize),
    MaxHeight(CssSize),
    FlexBasis(CssSize),
    Top(CssSize),
    Right(CssSize),
    Bottom(CssSize),
    Left(CssSize),
    MarginTop(CssSize),
    MarginRight(CssSize),
    MarginBottom(CssSize),
    MarginLeft(CssSize),
    MarginQuad(Box<[CssSize; 4]>),
    PaddingTop(CssSize),
    PaddingRight(CssSize),
    PaddingBottom(CssSize),
    PaddingLeft(CssSize),
    PaddingQuad(Box<[CssSize; 4]>),
    Gap(CssLen, CssLen),
    RowGap(CssLen),
    ColGap(CssLen),
    BorderWidth(CssLen),
    BorderTopWidth(CssLen),
    BorderRightWidth(CssLen),
    BorderBottomWidth(CssLen),
    BorderLeftWidth(CssLen),
    BorderRadius(CssSize),
    BorderRadiusQuad(Box<[CssSize; 4]>),
    BorderCornerRadius(u8, CssSize),
    BorderCollapse(bool),
    BorderSpacing(CssLen, CssLen),
    LineClamp(u16, bool),
    WebkitBoxVertical(bool),
    ContainerType(ContainerType),
    ContainerName(Option<Box<str>>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PseudoEl {
    Before,
    After,
    Placeholder,
    Slotted,
    Part,
    Other,
}

#[derive(Clone, Debug)]
pub(crate) struct CompiledRuleSel {
    pub(crate) sel: CompiledSelector,
    pub(crate) spec: (u32, u32, u32),
    pub(crate) pseudo: Option<PseudoEl>,
    pub(crate) slotted_arg: Vec<CompiledSelector>,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub decls: Vec<Decl>,
    pub layer: Option<String>,
    pub container_query: Option<(Option<String>, String)>,
    pub(crate) compiled: Vec<CompiledRuleSel>,
}

#[derive(Clone, Debug)]
pub struct Decl {
    pub prop: String,
    pub val: String,
    pub important: bool,
    pub parsed: ParsedDecl,
}

#[derive(Clone, Debug, Default)]
pub struct CssSheet {
    pub base_url: Option<String>,
    pub rules: Vec<(Option<String>, Rule)>,
    pub font_faces: Vec<FontFaceRule>,
    pub layer_order: Vec<String>,
    pub imports: Vec<String>,
    pub property_initials: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default)]
pub struct PseudoStyles {
    pub before: HashMap<NodeId, Rc<ComputedStyle>>,
    pub after: HashMap<NodeId, Rc<ComputedStyle>>,
}

static NEXT_ANON_LAYER_ID: AtomicUsize = AtomicUsize::new(1);

fn next_anon_layer_name() -> String {
    let id = NEXT_ANON_LAYER_ID.fetch_add(1, Ordering::Relaxed);
    format!("__anon_{id}")
}

#[inline]
fn next_after_escape(src: &str, backslash_idx: usize) -> usize {
    let next = backslash_idx + 1;
    if next < src.len() {
        next + src[next..].chars().next().map_or(1, char::len_utf8)
    } else {
        src.len()
    }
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
    parse_block(&cleaned, None, None, None, parsed_base.as_ref(), &mut sheet, 0);
    sheet
}

fn strip_comments(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().windows(2).any(|w| w == b"/*") {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let b = s.as_bytes();
    let mut quote: Option<u8> = None;
    while i < b.len() {
        if b[i] == b'\\' {
            let end = next_after_escape(s, i);
            out.push_str(&s[i..end]);
            i = end;
            continue;
        }
        if let Some(q) = quote {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            if b[i] == q || b[i] == b'\n' || b[i] == b'\r' {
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
    Cow::Owned(out)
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
    let mut prefixes: Vec<&str> = Vec::new();
    for (idx, ch) in full_name.char_indices() {
        if ch == '.' && idx > 0 {
            prefixes.push(&full_name[..idx]);
        }
    }
    prefixes.push(full_name);
    for pfx in prefixes {
        if order.iter().any(|existing| existing == pfx) {
            continue;
        }
        if let Some((parent, _)) = pfx.rsplit_once('.') {
            if let Some(parent_idx) = order.iter().position(|existing| existing == parent) {
                order.insert(parent_idx, pfx.to_string());
                continue;
            }
        }
        order.push(pfx.to_string());
    }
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

fn parse_at_rule_rest<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    let rest = strip_prefix_ascii_ci(header, name)?;
    if rest.is_empty() || rest.as_bytes()[0].is_ascii_whitespace() || rest.as_bytes()[0] == b'(' {
        Some(rest.trim())
    } else {
        None
    }
}

fn combine_media_queries(outer: Option<&str>, inner: &str) -> String {
    let inner_trimmed = inner.trim();
    let Some(prev) = outer.map(str::trim).filter(|s| !s.is_empty()) else {
        return inner_trimmed.to_string();
    };
    if inner_trimmed.is_empty() {
        return prev.to_string();
    }
    let outer_groups: Vec<&str> = split_top_level(prev, ',')
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let inner_groups: Vec<&str> = split_top_level(inner_trimmed, ',')
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if outer_groups.is_empty() {
        return inner_trimmed.to_string();
    }
    if inner_groups.is_empty() {
        return prev.to_string();
    }
    fn wrap_if_not(g: &str) -> Cow<'_, str> {
        let low = g.trim_start();
        if let Some(after_not) = strip_prefix_ascii_ci(low, "not") {
            if after_not.starts_with(char::is_whitespace) || after_not.starts_with('(') {
                return Cow::Owned(format!("({g})"));
            }
        }
        Cow::Borrowed(g)
    }
    let mut combined = Vec::with_capacity((outer_groups.len() * inner_groups.len()).min(64));
    'outer: for o in &outer_groups {
        let ow = wrap_if_not(o);
        for i in &inner_groups {
            if combined.len() >= 64 {
                break 'outer;
            }
            let iw = wrap_if_not(i);
            combined.push(format!("{ow} and {iw}"));
        }
    }
    combined.join(", ")
}

fn strip_outer_parens(s: &str) -> Option<&str> {
    let t = s.trim();
    if t.starts_with('(') && t.ends_with(')') && find_matching_paren(&t[1..]) == Some(t.len() - 2) {
        Some(t[1..t.len() - 1].trim())
    } else {
        None
    }
}

fn split_top_level_keyword<'a>(src: &'a str, kw: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let b = src.as_bytes();
    let kw_b = kw.as_bytes();
    let klen = kw_b.len();
    let mut start = 0usize;
    let mut parens = 0i32;
    let mut brackets = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i = next_after_escape(src, i);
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
            _ if parens == 0 && brackets == 0 && i > 0 && i + klen < b.len() => {
                let prev_ok = b[i - 1].is_ascii_whitespace() || b[i - 1] == b')';
                let next_ok = b[i + klen].is_ascii_whitespace() || b[i + klen] == b'(';
                if prev_ok && next_ok && b[i..i + klen].eq_ignore_ascii_case(kw_b) {
                    out.push(src[start..i].trim());
                    i += klen;
                    start = i;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if start <= src.len() {
        out.push(src[start..].trim());
    }
    out
}

fn strip_leading_not(s: &str) -> Option<&str> {
    let t = s.trim();
    let rest = strip_prefix_ascii_ci(t, "not")?;
    let first = *rest.as_bytes().first()?;
    if first.is_ascii_whitespace() || first == b'(' {
        Some(rest.trim())
    } else {
        None
    }
}

fn is_supported_css_prop(prop: &str, val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() {
        return false;
    }
    if prop.starts_with("--") {
        return true;
    }
    let is_supported_webkit = matches!(
        prop,
        "-webkit-mask-image" | "-webkit-mask" | "-webkit-line-clamp" | "-webkit-box-orient"
    );
    if !is_supported_webkit
        && (prop.starts_with("-moz-")
            || prop.starts_with("-ms-")
            || prop.starts_with("-o-")
            || prop.starts_with("-webkit-"))
    {
        return false;
    }
    let vl = v.to_ascii_lowercase();
    let has_var = contains_ascii_ci(v.as_bytes(), b"var(");
    let is_global_kw = matches!(
        vl.as_str(),
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    );
    match prop {
        "display" => {
            has_var
                || is_global_kw
                || matches!(
                    vl.as_str(),
                    "none"
                        | "block"
                        | "flow-root"
                        | "inline"
                        | "inline-block"
                        | "flex"
                        | "inline-flex"
                        | "grid"
                        | "inline-grid"
                        | "table"
                        | "table-row"
                        | "table-cell"
                        | "list-item"
                        | "contents"
                        | "-webkit-box"
                        | "-webkit-inline-box"
                )
        }
        "filter" => {
            has_var
                || is_global_kw
                || parse_filter(v, Color::BLACK, false, 16.0, 16.0, 1280.0, 800.0).is_some()
        }
        "line-clamp" | "-webkit-line-clamp" => {
            has_var || is_global_kw || parse_line_clamp(v, prop == "line-clamp").is_some()
        }
        "-webkit-box-orient" => {
            has_var
                || is_global_kw
                || matches!(
                    vl.as_str(),
                    "vertical" | "horizontal" | "block-axis" | "inline-axis"
                )
        }
        "border-collapse" => {
            has_var || is_global_kw || matches!(vl.as_str(), "collapse" | "separate")
        }
        "border-spacing" => true,
        "position" => {
            has_var
                || is_global_kw
                || matches!(vl.as_str(), "static" | "relative" | "absolute" | "fixed" | "sticky")
        }
        "white-space" => {
            has_var
                || is_global_kw
                || matches!(
                    vl.as_str(),
                    "normal" | "pre" | "pre-wrap" | "pre-line" | "nowrap" | "break-spaces"
                )
        }
        "color-scheme" => has_var || is_global_kw || parse_color_scheme(v).is_some(),
        "mask-image" | "-webkit-mask-image" | "mask" | "-webkit-mask" => true,
        "color"
        | "background-color"
        | "border-top-color"
        | "border-right-color"
        | "border-bottom-color"
        | "border-left-color"
        | "border-inline-start-color"
        | "border-inline-end-color"
        | "border-block-start-color"
        | "border-block-end-color" => {
            has_var
                || is_global_kw
                || vl == "currentcolor"
                || parse_color_ctx(v, Some(Color::BLACK), false, 0).is_some()
        }
        "border-color" | "border-inline-color" | "border-block-color" => {
            has_var
                || is_global_kw
                || split_ws_top_level(v)
                    .into_iter()
                    .all(|tok| parse_color_ctx(tok, Some(Color::BLACK), false, 0).is_some())
        }
        "grid-template-columns" | "grid-template-rows" | "grid-template" => {
            !vl.contains("subgrid") && !vl.contains("masonry")
        }
        "top"
        | "right"
        | "bottom"
        | "left"
        | "inset"
        | "inset-inline"
        | "inset-inline-start"
        | "inset-inline-end"
        | "inset-block"
        | "inset-block-start"
        | "inset-block-end"
        | "z-index"
        | "float"
        | "clear"
        | "overflow"
        | "overflow-x"
        | "overflow-y"
        | "background"
        | "background-image"
        | "background-size"
        | "background-repeat"
        | "background-position"
        | "background-position-x"
        | "background-position-y"
        | "fill"
        | "stroke"
        | "visibility"
        | "object-fit"
        | "text-overflow"
        | "aspect-ratio"
        | "box-shadow"
        | "content"
        | "font"
        | "font-size"
        | "font-weight"
        | "font-style"
        | "font-family"
        | "line-height"
        | "text-align"
        | "text-decoration"
        | "text-decoration-line"
        | "list-style"
        | "list-style-type"
        | "margin"
        | "margin-top"
        | "margin-right"
        | "margin-bottom"
        | "margin-left"
        | "margin-inline"
        | "margin-inline-start"
        | "margin-inline-end"
        | "margin-block"
        | "margin-block-start"
        | "margin-block-end"
        | "padding"
        | "padding-top"
        | "padding-right"
        | "padding-bottom"
        | "padding-left"
        | "padding-inline"
        | "padding-inline-start"
        | "padding-inline-end"
        | "padding-block"
        | "padding-block-start"
        | "padding-block-end"
        | "box-sizing"
        | "border"
        | "border-top"
        | "border-right"
        | "border-bottom"
        | "border-left"
        | "border-inline"
        | "border-inline-start"
        | "border-inline-end"
        | "border-block"
        | "border-block-start"
        | "border-block-end"
        | "border-width"
        | "border-top-width"
        | "border-right-width"
        | "border-bottom-width"
        | "border-left-width"
        | "border-inline-width"
        | "border-inline-start-width"
        | "border-inline-end-width"
        | "border-block-width"
        | "border-block-start-width"
        | "border-block-end-width"
        | "border-style"
        | "border-top-style"
        | "border-right-style"
        | "border-bottom-style"
        | "border-left-style"
        | "border-inline-style"
        | "border-inline-start-style"
        | "border-inline-end-style"
        | "border-block-style"
        | "border-block-start-style"
        | "border-block-end-style"
        | "border-radius"
        | "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-left-radius"
        | "border-bottom-right-radius"
        | "border-start-start-radius"
        | "border-start-end-radius"
        | "border-end-start-radius"
        | "border-end-end-radius"
        | "width"
        | "max-width"
        | "min-width"
        | "height"
        | "max-height"
        | "min-height"
        | "inline-size"
        | "max-inline-size"
        | "min-inline-size"
        | "block-size"
        | "max-block-size"
        | "min-block-size"
        | "flex-direction"
        | "flex-wrap"
        | "flex-grow"
        | "flex-shrink"
        | "flex-basis"
        | "flex"
        | "order"
        | "justify-content"
        | "align-items"
        | "justify-items"
        | "justify-self"
        | "align-self"
        | "place-items"
        | "place-content"
        | "place-self"
        | "gap"
        | "column-gap"
        | "row-gap"
        | "grid-template-areas"
        | "grid-auto-rows"
        | "grid-column"
        | "grid-row"
        | "grid-column-start"
        | "grid-column-end"
        | "grid-row-start"
        | "grid-row-end"
        | "grid-area"
        | "cursor"
        | "opacity"
        | "transform"
        | "transform-origin"
        | "container-type"
        | "container-name"
        | "container"
        | "all" => true,
        _ => false,
    }
}

fn supports_condition_matches(cond: &str, depth: usize) -> bool {
    if depth >= MAX_CSS_DEPTH {
        return false;
    }
    let s = cond.trim();
    if s.is_empty() {
        return false;
    }
    let or_parts = split_top_level_keyword(s, "or");
    if or_parts.len() > 1 {
        return or_parts.into_iter().any(|p| supports_condition_matches(p, depth + 1));
    }
    let and_parts = split_top_level_keyword(s, "and");
    if and_parts.len() > 1 {
        return and_parts.into_iter().all(|p| supports_condition_matches(p, depth + 1));
    }
    if let Some(rest) = strip_leading_not(s) {
        return !supports_condition_matches(rest, depth + 1);
    }
    if let Some(inner) = strip_css_fn(s, "selector(") {
        let compiled = compile_selector_list(inner.trim());
        return !compiled.is_empty()
            && compiled.iter().all(|c| {
                matches!(
                    c.pseudo_el.as_deref(),
                    None | Some("before") | Some("after") | Some("placeholder") | Some("slotted") | Some("part")
                )
            });
    }
    if let Some(inner) = strip_outer_parens(s) {
        if split_top_level_keyword(inner, "or").len() > 1
            || split_top_level_keyword(inner, "and").len() > 1
            || strip_leading_not(inner).is_some()
            || strip_outer_parens(inner).is_some()
            || strip_css_fn(inner, "selector(").is_some()
        {
            return supports_condition_matches(inner, depth + 1);
        }
        if let Some((raw_prop, raw_val)) = inner.split_once(':') {
            let prop_raw = raw_prop.trim();
            let mut val = raw_val.trim();
            if let Some(stripped) = strip_suffix_ascii_ci(val, "!important") {
                val = stripped.trim();
            }
            if prop_raw.starts_with("--") {
                return true;
            }
            let prop_low = prop_raw.to_ascii_lowercase();
            return is_supported_css_prop(&prop_low, val);
        }
        return false;
    }
    false
}

fn extract_container_query(cond: &str) -> (Option<String>, String) {
    let trimmed = cond.trim();
    let (name, without_name) = if trimmed.starts_with('(') || strip_leading_not(trimmed).is_some() {
        (None, trimmed)
    } else if let Some((first, rest)) = trimmed.split_once(char::is_whitespace) {
        let rest_t = rest.trim();
        if !first.eq_ignore_ascii_case("and")
            && !first.eq_ignore_ascii_case("or")
            && (rest_t.starts_with('(') || strip_leading_not(rest_t).is_some())
        {
            (Some(first.to_string()), rest_t)
        } else {
            (None, trimmed)
        }
    } else {
        (None, trimmed)
    };
    let mut normalized = without_name.to_ascii_lowercase();
    for (from, to) in [
        ("min-inline-size", "min-width"),
        ("max-inline-size", "max-width"),
        ("inline-size", "width"),
        ("min-block-size", "min-height"),
        ("max-block-size", "max-height"),
        ("block-size", "height"),
    ] {
        if normalized.contains(from) {
            normalized = normalized.replace(from, to);
        }
    }
    (name, normalized)
}

fn combine_container_queries(
    outer: Option<&(Option<String>, String)>,
    inner: (Option<String>, String),
) -> (Option<String>, String) {
    match outer {
        None => inner,
        Some((outer_name, outer_cond)) => {
            let cond = combine_media_queries(Some(outer_cond.as_str()), &inner.1);
            let name = inner.0.or_else(|| outer_name.clone());
            (name, cond)
        }
    }
}

fn parse_property_initial_value(body: &str) -> Option<String> {
    let mut found = None;
    for part in split_decls(body) {
        let Some((prop, raw_val)) = part.split_once(':') else { continue };
        if prop.trim().eq_ignore_ascii_case("initial-value") {
            let mut val = raw_val.trim();
            if let Some(stripped) = strip_suffix_ascii_ci(val, "!important") {
                val = stripped.trim();
            }
            found = Some(val.to_string());
        }
    }
    found
}

fn compile_rule_selectors(selectors: &[String]) -> Vec<CompiledRuleSel> {
    let mut out = Vec::with_capacity(selectors.len());
    for sel_str in selectors {
        for (raw, sel) in compile_selector_list_with_raw(sel_str) {
            let pseudo = match sel.pseudo_el.as_deref() {
                None => None,
                Some("before") => Some(PseudoEl::Before),
                Some("after") => Some(PseudoEl::After),
                Some("placeholder") => Some(PseudoEl::Placeholder),
                Some("slotted") => Some(PseudoEl::Slotted),
                Some("part") => Some(PseudoEl::Part),
                Some(_) => Some(PseudoEl::Other),
            };
            let slotted_arg = if pseudo == Some(PseudoEl::Slotted) {
                sel.pseudo_arg
                    .as_deref()
                    .map(compile_selector_list)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let sp = specificity(raw);
            out.push(CompiledRuleSel {
                sel,
                spec: (sp.0 as u32, sp.1 as u32, sp.2 as u32),
                pseudo,
                slotted_arg,
            });
        }
    }
    out
}

fn push_style_rule(
    selectors: &[String],
    mut decls: Vec<Decl>,
    media: Option<&str>,
    current_layer: Option<&str>,
    container_query: Option<&(Option<String>, String)>,
    base_url: Option<&ParsedUrl>,
    sheet: &mut CssSheet,
) {
    if selectors.is_empty() || decls.is_empty() {
        return;
    }
    if let Some(base) = base_url {
        for d in &mut decls {
            if matches!(
                d.prop.as_str(),
                "background-image" | "background" | "mask-image" | "-webkit-mask-image" | "mask" | "-webkit-mask"
            ) {
                let resolved = resolve_css_urls(&d.val, base);
                if resolved != d.val {
                    d.val = resolved;
                    d.parsed = pre_parse_decl(&d.prop, &d.val);
                }
            }
        }
    }
    let compiled = compile_rule_selectors(selectors);
    sheet.rules.push((
        media.map(String::from),
        Rule {
            decls,
            layer: current_layer.map(String::from),
            container_query: container_query.cloned(),
            compiled,
        },
    ));
}

fn contains_nesting_amp(sel: &str) -> bool {
    let b = sel.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut brackets = 0i32;
    while i < b.len() {
        if b[i] == b'\\' {
            i = next_after_escape(sel, i);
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
            b'[' => brackets += 1,
            b']' => brackets = (brackets - 1).max(0),
            b'&' if brackets == 0 => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

fn replace_nesting_amp(sel: &str, parent: &str) -> String {
    let b = sel.as_bytes();
    let mut out = String::with_capacity(sel.len() + parent.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut brackets = 0i32;
    while i < b.len() {
        if b[i] == b'\\' {
            let end = next_after_escape(sel, i);
            out.push_str(&sel[i..end]);
            i = end;
            continue;
        }
        if let Some(q) = quote {
            let ch = sel[i..].chars().next().unwrap();
            out.push(ch);
            if b[i] == q {
                quote = None;
            }
            i += ch.len_utf8();
            continue;
        }
        match b[i] {
            b'"' | b'\'' => {
                quote = Some(b[i]);
                out.push(b[i] as char);
                i += 1;
            }
            b'[' => {
                brackets += 1;
                out.push('[');
                i += 1;
            }
            b']' => {
                brackets = (brackets - 1).max(0);
                out.push(']');
                i += 1;
            }
            b'&' if brackets == 0 => {
                out.push_str(parent);
                i += 1;
            }
            _ => {
                let ch = sel[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn resolve_nested_selectors(parents: &[String], child_header: &str) -> Vec<String> {
    let children: Vec<&str> = split_top_level(child_header, ',')
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Vec::new();
    'outer: for child in children {
        let has_amp = contains_nesting_amp(child);
        for parent in parents {
            if out.len() >= 64 {
                break 'outer;
            }
            let resolved = if has_amp {
                replace_nesting_amp(child, parent)
            } else {
                format!("{parent} {child}")
            };
            let trimmed = resolved.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

fn parse_css_len(s: &str) -> Option<CssLen> {
    let t = s.trim();
    if t.is_empty() || t.as_bytes().contains(&b'(') {
        return None;
    }
    if t == "0" || t == "+0" || t == "-0" {
        return Some(CssLen::Px(0.0));
    }
    let len = if let Some(n) = strip_suffix_ascii_ci(t, "px") {
        n.trim().parse::<f32>().ok().map(CssLen::Px)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "rem") {
        n.trim().parse::<f32>().ok().map(CssLen::Rem)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "em") {
        n.trim().parse::<f32>().ok().map(CssLen::Em)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "ch") {
        n.trim().parse::<f32>().ok().map(CssLen::Ch)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "ex") {
        n.trim().parse::<f32>().ok().map(CssLen::Ex)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "pt") {
        n.trim().parse::<f32>().ok().map(|v| CssLen::Px(v * 96.0 / 72.0))
    } else if let Some(n) = strip_suffix_ascii_ci(t, "dvw")
        .or_else(|| strip_suffix_ascii_ci(t, "svw"))
        .or_else(|| strip_suffix_ascii_ci(t, "lvw"))
    {
        n.trim().parse::<f32>().ok().map(CssLen::Vw)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "dvh")
        .or_else(|| strip_suffix_ascii_ci(t, "svh"))
        .or_else(|| strip_suffix_ascii_ci(t, "lvh"))
    {
        n.trim().parse::<f32>().ok().map(CssLen::Vh)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "cqmin") {
        n.trim().parse::<f32>().ok().map(CssLen::Cqmin)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "cqmax") {
        n.trim().parse::<f32>().ok().map(CssLen::Cqmax)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "cqw")
        .or_else(|| strip_suffix_ascii_ci(t, "cqi"))
    {
        n.trim().parse::<f32>().ok().map(CssLen::Cqw)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "cqh")
        .or_else(|| strip_suffix_ascii_ci(t, "cqb"))
    {
        n.trim().parse::<f32>().ok().map(CssLen::Cqh)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "vmin") {
        n.trim().parse::<f32>().ok().map(CssLen::Vmin)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "vmax") {
        n.trim().parse::<f32>().ok().map(CssLen::Vmax)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "vw") {
        n.trim().parse::<f32>().ok().map(CssLen::Vw)
    } else if let Some(n) = strip_suffix_ascii_ci(t, "vh") {
        n.trim().parse::<f32>().ok().map(CssLen::Vh)
    } else {
        None
    }?;
    let finite = match len {
        CssLen::Px(v)
        | CssLen::Em(v)
        | CssLen::Rem(v)
        | CssLen::Ch(v)
        | CssLen::Ex(v)
        | CssLen::Vw(v)
        | CssLen::Vh(v)
        | CssLen::Vmin(v)
        | CssLen::Vmax(v)
        | CssLen::Cqw(v)
        | CssLen::Cqh(v)
        | CssLen::Cqmin(v)
        | CssLen::Cqmax(v) => v.is_finite(),
    };
    finite.then_some(len)
}

fn parse_css_size(s: &str) -> Option<CssSize> {
    let t = s.trim();
    if t.is_empty() || t.as_bytes().contains(&b'(') {
        return None;
    }
    if t.eq_ignore_ascii_case("auto") || t.eq_ignore_ascii_case("none") {
        return Some(CssSize::Auto);
    }
    if let Some(p) = t.strip_suffix('%') {
        let n = p.trim().parse::<f32>().ok()?;
        return n.is_finite().then_some(CssSize::Pct(n));
    }
    parse_css_len(t).map(CssSize::Len)
}

fn parse_css_margin_item(s: &str) -> Option<CssSize> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("auto") {
        Some(CssSize::Auto)
    } else {
        parse_css_len(t).map(CssSize::Len)
    }
}

fn parse_css_padding_item(s: &str) -> Option<CssSize> {
    let t = s.trim();
    if t.is_empty() || t.as_bytes().contains(&b'(') {
        return None;
    }
    if let Some(p) = t.strip_suffix('%') {
        let n = p.trim().parse::<f32>().ok()?;
        return n.is_finite().then_some(CssSize::Pct(n));
    }
    parse_css_len(t).map(CssSize::Len)
}

#[inline]
fn resolve_padding_css_size(
    sz: CssSize,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
    cw: f32,
    ch: f32,
) -> (f32, f32) {
    match sz {
        CssSize::Len(l) => (l.resolve(em, rem, vw, vh, cw, ch).max(0.0), 0.0),
        CssSize::Pct(p) => (0.0, p.max(0.0)),
        CssSize::Auto => (0.0, 0.0),
    }
}

fn parse_css_border_width(s: &str) -> Option<CssLen> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("thin") {
        Some(CssLen::Px(1.0))
    } else if t.eq_ignore_ascii_case("medium") {
        Some(CssLen::Px(3.0))
    } else if t.eq_ignore_ascii_case("thick") {
        Some(CssLen::Px(5.0))
    } else {
        parse_css_len(t)
    }
}

fn pre_parse_color(s: &str) -> Option<ParsedColor> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("currentcolor") {
        return Some(ParsedColor::CurrentColor);
    }
    if let Some(inner) = strip_css_fn(t, "light-dark(") {
        let parts = split_top_level(inner, ',');
        if parts.len() != 2 {
            return None;
        }
        if contains_ascii_ci(parts[0].as_bytes(), b"currentcolor")
            || contains_ascii_ci(parts[1].as_bytes(), b"currentcolor")
            || contains_ascii_ci(parts[0].as_bytes(), b"light-dark(")
            || contains_ascii_ci(parts[1].as_bytes(), b"light-dark(")
        {
            return None;
        }
        let light = parse_color_ctx(parts[0], None, false, 0)?;
        let dark = parse_color_ctx(parts[1], None, true, 0)?;
        return Some(ParsedColor::LightDark(light, dark));
    }
    if contains_ascii_ci(t.as_bytes(), b"currentcolor")
        || contains_ascii_ci(t.as_bytes(), b"light-dark(")
    {
        return None;
    }
    parse_color_ctx(t, None, false, 0).map(ParsedColor::Static)
}

fn is_valid_color_scheme_ident(tok: &str) -> bool {
    let mut chars = tok.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '-') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn parse_color_scheme(v: &str) -> Option<ColorScheme> {
    let toks: Vec<&str> = v.split_ascii_whitespace().collect();
    if toks.is_empty() {
        return None;
    }
    if toks.len() == 1 && toks[0].eq_ignore_ascii_case("normal") {
        return Some(ColorScheme::Normal);
    }
    let mut has_light = false;
    let mut has_dark = false;
    let mut has_only = false;
    let mut scheme_count = 0usize;
    for (idx, tok) in toks.iter().enumerate() {
        let tl = tok.to_ascii_lowercase();
        match tl.as_str() {
            "normal" => return None,
            "only" => {
                if has_only || (idx != 0 && idx + 1 != toks.len()) {
                    return None;
                }
                has_only = true;
            }
            "light" => {
                has_light = true;
                scheme_count += 1;
            }
            "dark" => {
                has_dark = true;
                scheme_count += 1;
            }
            _ if is_valid_color_scheme_ident(&tl) => {
                scheme_count += 1;
            }
            _ => return None,
        }
    }
    if scheme_count == 0 {
        return None;
    }
    Some(match (has_light, has_dark) {
        (true, true) => ColorScheme::LightDark,
        (true, false) => ColorScheme::Light,
        (false, true) => ColorScheme::Dark,
        (false, false) => ColorScheme::Normal,
    })
}

fn parse_container_type(vl: &str) -> Option<ContainerType> {
    match vl {
        "normal" => Some(ContainerType::Normal),
        "inline-size" => Some(ContainerType::InlineSize),
        "size" => Some(ContainerType::Size),
        _ => None,
    }
}

fn parse_container_name(v: &str) -> Option<Option<String>> {
    let t = v.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("none") {
        return Some(None);
    }
    let mut valid = false;
    for tok in t.split_ascii_whitespace() {
        if tok.eq_ignore_ascii_case("and")
            || tok.eq_ignore_ascii_case("or")
            || tok.eq_ignore_ascii_case("not")
            || tok.eq_ignore_ascii_case("none")
        {
            return None;
        }
        valid = true;
    }
    valid.then(|| Some(t.to_string()))
}

fn parse_overflow_strict(tok: &str) -> Option<Overflow> {
    if tok.eq_ignore_ascii_case("visible") {
        Some(Overflow::Visible)
    } else if tok.eq_ignore_ascii_case("hidden") || tok.eq_ignore_ascii_case("clip") {
        Some(Overflow::Hidden)
    } else if tok.eq_ignore_ascii_case("scroll") {
        Some(Overflow::Scroll)
    } else if tok.eq_ignore_ascii_case("auto") {
        Some(Overflow::Auto)
    } else {
        None
    }
}

fn parse_align_strict(vl: &str) -> Option<AlignItems> {
    match vl {
        "stretch" | "normal" => Some(AlignItems::Stretch),
        "flex-start" | "start" => Some(AlignItems::Start),
        "center" => Some(AlignItems::Center),
        "flex-end" | "end" => Some(AlignItems::End),
        _ => None,
    }
}

fn parse_justify_strict(vl: &str) -> Option<JustifyContent> {
    match vl {
        "flex-start" | "start" | "left" | "normal" => Some(JustifyContent::Start),
        "center" => Some(JustifyContent::Center),
        "flex-end" | "end" | "right" => Some(JustifyContent::End),
        "space-between" => Some(JustifyContent::SpaceBetween),
        "space-around" | "space-evenly" => Some(JustifyContent::SpaceAround),
        _ => None,
    }
}

fn pre_parse_decl(prop: &str, val: &str) -> ParsedDecl {
    if prop.starts_with("--") || prop == "all" {
        return ParsedDecl::Raw;
    }
    let v = val.trim();
    if v.is_empty() || contains_ascii_ci(v.as_bytes(), b"var(") {
        return ParsedDecl::Raw;
    }
    if v.eq_ignore_ascii_case("inherit") {
        return ParsedDecl::CssWide(CssWideKw::Inherit);
    }
    if v.eq_ignore_ascii_case("initial") {
        return ParsedDecl::CssWide(CssWideKw::Initial);
    }
    if v.eq_ignore_ascii_case("unset") {
        return ParsedDecl::CssWide(CssWideKw::Unset);
    }
    if v.eq_ignore_ascii_case("revert") {
        return ParsedDecl::CssWide(CssWideKw::Revert);
    }
    if v.eq_ignore_ascii_case("revert-layer") {
        return ParsedDecl::CssWide(CssWideKw::RevertLayer);
    }
    match prop {
        "display" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "none" => ParsedDecl::Display(Display::None),
                "block" | "flow-root" => ParsedDecl::Display(Display::Block),
                "inline" => ParsedDecl::Display(Display::Inline),
                "inline-block" => ParsedDecl::Display(Display::InlineBlock),
                "flex" => ParsedDecl::Display(Display::Flex),
                "inline-flex" => ParsedDecl::Display(Display::InlineFlex),
                "grid" => ParsedDecl::Display(Display::Grid),
                "inline-grid" => ParsedDecl::Display(Display::InlineGrid),
                "table" => ParsedDecl::Display(Display::Table),
                "table-row" => ParsedDecl::Display(Display::TableRow),
                "table-cell" => ParsedDecl::Display(Display::TableCell),
                "list-item" => ParsedDecl::Display(Display::ListItem),
                "contents" => ParsedDecl::Display(Display::Contents),
                "-webkit-box" => ParsedDecl::WebkitBoxDisplay(Display::Block),
                "-webkit-inline-box" => ParsedDecl::WebkitBoxDisplay(Display::InlineBlock),
                _ => ParsedDecl::Raw,
            }
        }
        "line-clamp" | "-webkit-line-clamp" => {
            let is_std = prop == "line-clamp";
            parse_line_clamp(v, is_std).map_or(ParsedDecl::Raw, |n| {
                ParsedDecl::LineClamp(n, is_std && n > 0)
            })
        }
        "-webkit-box-orient" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "vertical" | "block-axis" => ParsedDecl::WebkitBoxVertical(true),
                "horizontal" | "inline-axis" => ParsedDecl::WebkitBoxVertical(false),
                _ => ParsedDecl::Raw,
            }
        }
        "border-collapse" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "collapse" => ParsedDecl::BorderCollapse(true),
                "separate" => ParsedDecl::BorderCollapse(false),
                _ => ParsedDecl::Raw,
            }
        }
        "border-spacing" => {
            if v.as_bytes().contains(&b'(') {
                ParsedDecl::Raw
            } else {
                let mut it = v.split_ascii_whitespace();
                match (it.next(), it.next(), it.next()) {
                    (Some(a), None, None) => parse_css_len(a)
                        .filter(|&l| css_len_is_non_negative(l))
                        .map_or(ParsedDecl::Raw, |l| ParsedDecl::BorderSpacing(l, l)),
                    (Some(a), Some(b), None) => parse_css_len(a)
                        .filter(|&l| css_len_is_non_negative(l))
                        .zip(parse_css_len(b).filter(|&l| css_len_is_non_negative(l)))
                        .map_or(ParsedDecl::Raw, |(x, y)| ParsedDecl::BorderSpacing(x, y)),
                    _ => ParsedDecl::Raw,
                }
            }
        }
        "position" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "static" => ParsedDecl::Position(Position::Static),
                "relative" => ParsedDecl::Position(Position::Relative),
                "absolute" => ParsedDecl::Position(Position::Absolute),
                "fixed" => ParsedDecl::Position(Position::Fixed),
                "sticky" => ParsedDecl::Position(Position::Sticky),
                _ => ParsedDecl::Raw,
            }
        }
        "float" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "none" => ParsedDecl::Float(Float::None),
                "left" => ParsedDecl::Float(Float::Left),
                "right" => ParsedDecl::Float(Float::Right),
                _ => ParsedDecl::Raw,
            }
        }
        "clear" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "none" => ParsedDecl::Clear(Clear::None),
                "left" => ParsedDecl::Clear(Clear::Left),
                "right" => ParsedDecl::Clear(Clear::Right),
                "both" => ParsedDecl::Clear(Clear::Both),
                _ => ParsedDecl::Raw,
            }
        }
        "overflow" => {
            let mut it = v.split_ascii_whitespace();
            match (it.next(), it.next(), it.next()) {
                (Some(a), None, None) => parse_overflow_strict(a)
                    .map_or(ParsedDecl::Raw, |o| ParsedDecl::Overflow(o, o)),
                (Some(a), Some(b), None) => parse_overflow_strict(a)
                    .zip(parse_overflow_strict(b))
                    .map_or(ParsedDecl::Raw, |(ox, oy)| ParsedDecl::Overflow(ox, oy)),
                _ => ParsedDecl::Raw,
            }
        }
        "overflow-x" => parse_overflow_strict(v).map_or(ParsedDecl::Raw, ParsedDecl::OverflowX),
        "overflow-y" => parse_overflow_strict(v).map_or(ParsedDecl::Raw, ParsedDecl::OverflowY),
        "visibility" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "visible" => ParsedDecl::Visibility(Visibility::Visible),
                "hidden" => ParsedDecl::Visibility(Visibility::Hidden),
                "collapse" => ParsedDecl::Visibility(Visibility::Collapse),
                _ => ParsedDecl::Raw,
            }
        }
        "object-fit" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "fill" => ParsedDecl::ObjectFit(ObjectFit::Fill),
                "contain" => ParsedDecl::ObjectFit(ObjectFit::Contain),
                "cover" => ParsedDecl::ObjectFit(ObjectFit::Cover),
                "none" => ParsedDecl::ObjectFit(ObjectFit::None),
                "scale-down" => ParsedDecl::ObjectFit(ObjectFit::ScaleDown),
                _ => ParsedDecl::Raw,
            }
        }
        "text-overflow" => {
            if v.eq_ignore_ascii_case("ellipsis") {
                ParsedDecl::TextOverflowEllipsis(true)
            } else if v.eq_ignore_ascii_case("clip") {
                ParsedDecl::TextOverflowEllipsis(false)
            } else {
                ParsedDecl::Raw
            }
        }
        "box-sizing" => {
            if v.eq_ignore_ascii_case("border-box") {
                ParsedDecl::BoxSizingBorder(true)
            } else if v.eq_ignore_ascii_case("content-box") {
                ParsedDecl::BoxSizingBorder(false)
            } else {
                ParsedDecl::Raw
            }
        }
        "flex-direction" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "row" | "row-reverse" => ParsedDecl::FlexDirection(FlexDirection::Row),
                "column" | "column-reverse" => ParsedDecl::FlexDirection(FlexDirection::Column),
                _ => ParsedDecl::Raw,
            }
        }
        "flex-wrap" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "wrap" | "wrap-reverse" => ParsedDecl::FlexWrap(true),
                "nowrap" => ParsedDecl::FlexWrap(false),
                _ => ParsedDecl::Raw,
            }
        }
        "justify-content" => parse_justify_strict(&v.to_ascii_lowercase())
            .map_or(ParsedDecl::Raw, ParsedDecl::JustifyContent),
        "align-items" => parse_align_strict(&v.to_ascii_lowercase())
            .map_or(ParsedDecl::Raw, ParsedDecl::AlignItems),
        "align-self" => {
            let vl = v.to_ascii_lowercase();
            if vl == "auto" {
                ParsedDecl::AlignSelf(None)
            } else {
                parse_align_strict(&vl).map_or(ParsedDecl::Raw, |a| ParsedDecl::AlignSelf(Some(a)))
            }
        }
        "text-align" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "left" | "start" => ParsedDecl::TextAlign(TextAlign::Left),
                "center" => ParsedDecl::TextAlign(TextAlign::Center),
                "right" | "end" => ParsedDecl::TextAlign(TextAlign::Right),
                _ => ParsedDecl::Raw,
            }
        }
        "text-decoration" | "text-decoration-line" => {
            let vl = v.to_ascii_lowercase();
            if vl.contains("underline") {
                ParsedDecl::TextDeco(TextDeco::Underline)
            } else if vl.contains("line-through") {
                ParsedDecl::TextDeco(TextDeco::LineThrough)
            } else {
                ParsedDecl::TextDeco(TextDeco::None)
            }
        }
        "white-space" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "normal" => ParsedDecl::WhiteSpace(WhiteSpace::Normal),
                "pre" => ParsedDecl::WhiteSpace(WhiteSpace::Pre),
                "pre-wrap" | "break-spaces" => ParsedDecl::WhiteSpace(WhiteSpace::PreWrap),
                "pre-line" => ParsedDecl::WhiteSpace(WhiteSpace::PreLine),
                "nowrap" => ParsedDecl::WhiteSpace(WhiteSpace::NoWrap),
                _ => ParsedDecl::Raw,
            }
        }
        "list-style" | "list-style-type" => {
            let vl = v.to_ascii_lowercase();
            parse_list_style_none(prop, v, &vl).map_or(ParsedDecl::Raw, ParsedDecl::ListStyleNone)
        }
        "font-style" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "italic" | "oblique" => ParsedDecl::FontItalic(true),
                "normal" => ParsedDecl::FontItalic(false),
                _ => ParsedDecl::Raw,
            }
        }
        "font-weight" => parse_font_weight(v).map_or(ParsedDecl::Raw, ParsedDecl::FontWeight),
        "cursor" => {
            let vl = v.to_ascii_lowercase();
            match vl.as_str() {
                "default" | "auto" => ParsedDecl::Cursor(CursorKind::Default),
                "pointer" => ParsedDecl::Cursor(CursorKind::Pointer),
                "text" => ParsedDecl::Cursor(CursorKind::Text),
                "not-allowed" => ParsedDecl::Cursor(CursorKind::NotAllowed),
                _ => ParsedDecl::Raw,
            }
        }
        "background-repeat" => parse_bg_repeat(&v.to_ascii_lowercase())
            .map_or(ParsedDecl::Raw, ParsedDecl::BgRepeat),
        "z-index" => {
            if v.eq_ignore_ascii_case("auto") {
                ParsedDecl::ZIndex(None)
            } else if let Ok(z) = v.parse::<i32>() {
                ParsedDecl::ZIndex(Some(z))
            } else {
                ParsedDecl::Raw
            }
        }
        "opacity" => v
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
            .map_or(ParsedDecl::Raw, |n| ParsedDecl::Opacity(n.clamp(0.0, 1.0))),
        "flex-grow" => v
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
            .map_or(ParsedDecl::Raw, |n| ParsedDecl::FlexGrow(n.max(0.0))),
        "flex-shrink" => v
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
            .map_or(ParsedDecl::Raw, |n| ParsedDecl::FlexShrink(n.max(0.0))),
        "order" => v.parse::<i32>().ok().map_or(ParsedDecl::Raw, ParsedDecl::Order),
        "aspect-ratio" => {
            let vl = v.to_ascii_lowercase();
            if vl == "auto" {
                ParsedDecl::AspectRatio(None)
            } else {
                parse_aspect_ratio(&vl)
                    .map_or(ParsedDecl::Raw, |r| ParsedDecl::AspectRatio(Some(r)))
            }
        }
        "line-height" => {
            if let Some(mult) = v.parse::<f32>().ok().filter(|n| n.is_finite()) {
                ParsedDecl::LineHeightNum(mult.clamp(0.8, 3.0))
            } else if let Some(len) = parse_css_len(v) {
                ParsedDecl::LineHeightLen(len)
            } else {
                ParsedDecl::Raw
            }
        }
        "color" => pre_parse_color(v).map_or(ParsedDecl::Raw, ParsedDecl::Color),
        "color-scheme" => parse_color_scheme(v).map_or(ParsedDecl::Raw, ParsedDecl::ColorScheme),
        "background-color" => pre_parse_color(v).map_or(ParsedDecl::Raw, ParsedDecl::BgColor),
        "border-color" => {
            if split_ws_top_level(v).len() == 1 {
                pre_parse_color(v).map_or(ParsedDecl::Raw, ParsedDecl::BorderColor)
            } else {
                ParsedDecl::Raw
            }
        }
        "fill" => pre_parse_color(v).map_or(ParsedDecl::Raw, ParsedDecl::Fill),
        "stroke" => pre_parse_color(v).map_or(ParsedDecl::Raw, ParsedDecl::Stroke),
        "font-size" => {
            if let Some(len) = parse_css_len(v) {
                ParsedDecl::FontSize(len)
            } else if let Some(p) = v
                .strip_suffix('%')
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|n| n.is_finite())
            {
                ParsedDecl::FontSize(CssLen::Em(p / 100.0))
            } else {
                let vl = v.to_ascii_lowercase();
                match vl.as_str() {
                    "xx-small" => ParsedDecl::FontSize(CssLen::Px(9.0)),
                    "x-small" => ParsedDecl::FontSize(CssLen::Px(10.0)),
                    "small" => ParsedDecl::FontSize(CssLen::Px(13.0)),
                    "medium" => ParsedDecl::FontSize(CssLen::Px(16.0)),
                    "large" => ParsedDecl::FontSize(CssLen::Px(18.0)),
                    "x-large" => ParsedDecl::FontSize(CssLen::Px(24.0)),
                    "xx-large" => ParsedDecl::FontSize(CssLen::Px(32.0)),
                    "smaller" => ParsedDecl::FontSize(CssLen::Em(0.833)),
                    "larger" => ParsedDecl::FontSize(CssLen::Em(1.2)),
                    _ => ParsedDecl::Raw,
                }
            }
        }
        "font-family" => {
            let fams: Vec<String> = split_top_level(v, ',')
                .into_iter()
                .map(|s| unquote(s.trim()).to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let mono = fams.iter().any(|f| {
                let fl = f.to_ascii_lowercase();
                fl.contains("mono") || fl.contains("consolas") || fl.contains("courier")
            });
            ParsedDecl::FontFamily(Arc::from(fams), mono)
        }
        "width" | "inline-size" => parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::Width),
        "height" | "block-size" => parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::Height),
        "min-width" | "min-inline-size" => {
            parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::MinWidth)
        }
        "max-width" | "max-inline-size" => {
            parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::MaxWidth)
        }
        "min-height" | "min-block-size" => {
            parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::MinHeight)
        }
        "max-height" | "max-block-size" => {
            parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::MaxHeight)
        }
        "flex-basis" => parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::FlexBasis),
        "top" | "inset-block-start" => parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::Top),
        "right" | "inset-inline-end" => {
            parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::Right)
        }
        "bottom" | "inset-block-end" => {
            parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::Bottom)
        }
        "left" | "inset-inline-start" => {
            parse_css_size(v).map_or(ParsedDecl::Raw, ParsedDecl::Left)
        }
        "margin-top" | "margin-block-start" => {
            parse_css_margin_item(v).map_or(ParsedDecl::Raw, ParsedDecl::MarginTop)
        }
        "margin-right" | "margin-inline-end" => {
            parse_css_margin_item(v).map_or(ParsedDecl::Raw, ParsedDecl::MarginRight)
        }
        "margin-bottom" | "margin-block-end" => {
            parse_css_margin_item(v).map_or(ParsedDecl::Raw, ParsedDecl::MarginBottom)
        }
        "margin-left" | "margin-inline-start" => {
            parse_css_margin_item(v).map_or(ParsedDecl::Raw, ParsedDecl::MarginLeft)
        }
        "margin" => {
            if v.as_bytes().contains(&b'(') {
                ParsedDecl::Raw
            } else {
                let mut toks = [CssSize::Auto; 4];
                let mut n = 0usize;
                let mut ok = true;
                for tok in v.split_ascii_whitespace() {
                    if n >= 4 {
                        ok = false;
                        break;
                    }
                    if let Some(sz) = parse_css_margin_item(tok) {
                        toks[n] = sz;
                        n += 1;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    ParsedDecl::Raw
                } else {
                    match n {
                        1 => ParsedDecl::MarginQuad(Box::new([toks[0], toks[0], toks[0], toks[0]])),
                        2 => ParsedDecl::MarginQuad(Box::new([toks[0], toks[1], toks[0], toks[1]])),
                        3 => ParsedDecl::MarginQuad(Box::new([toks[0], toks[1], toks[2], toks[1]])),
                        4 => ParsedDecl::MarginQuad(Box::new(toks)),
                        _ => ParsedDecl::Raw,
                    }
                }
            }
        }
        "padding-top" | "padding-block-start" => {
            parse_css_padding_item(v).map_or(ParsedDecl::Raw, ParsedDecl::PaddingTop)
        }
        "padding-right" | "padding-inline-end" => {
            parse_css_padding_item(v).map_or(ParsedDecl::Raw, ParsedDecl::PaddingRight)
        }
        "padding-bottom" | "padding-block-end" => {
            parse_css_padding_item(v).map_or(ParsedDecl::Raw, ParsedDecl::PaddingBottom)
        }
        "padding-left" | "padding-inline-start" => {
            parse_css_padding_item(v).map_or(ParsedDecl::Raw, ParsedDecl::PaddingLeft)
        }
        "padding" => {
            if v.as_bytes().contains(&b'(') {
                ParsedDecl::Raw
            } else {
                let mut toks = [CssSize::Len(CssLen::Px(0.0)); 4];
                let mut n = 0usize;
                let mut ok = true;
                for tok in v.split_ascii_whitespace() {
                    if n >= 4 {
                        ok = false;
                        break;
                    }
                    if let Some(sz) = parse_css_padding_item(tok) {
                        toks[n] = sz;
                        n += 1;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    ParsedDecl::Raw
                } else {
                    match n {
                        1 => ParsedDecl::PaddingQuad(Box::new([toks[0], toks[0], toks[0], toks[0]])),
                        2 => ParsedDecl::PaddingQuad(Box::new([toks[0], toks[1], toks[0], toks[1]])),
                        3 => ParsedDecl::PaddingQuad(Box::new([toks[0], toks[1], toks[2], toks[1]])),
                        4 => ParsedDecl::PaddingQuad(Box::new(toks)),
                        _ => ParsedDecl::Raw,
                    }
                }
            }
        }
        "gap" => {
            if v.as_bytes().contains(&b'(') {
                ParsedDecl::Raw
            } else {
                let mut it = v.split_ascii_whitespace();
                match (it.next(), it.next(), it.next()) {
                    (Some(a), None, None) => {
                        parse_css_len(a).map_or(ParsedDecl::Raw, |l| ParsedDecl::Gap(l, l))
                    }
                    (Some(a), Some(b), None) => parse_css_len(a)
                        .zip(parse_css_len(b))
                        .map_or(ParsedDecl::Raw, |(r, c)| ParsedDecl::Gap(r, c)),
                    _ => ParsedDecl::Raw,
                }
            }
        }
        "row-gap" => parse_css_len(v).map_or(ParsedDecl::Raw, ParsedDecl::RowGap),
        "column-gap" => parse_css_len(v).map_or(ParsedDecl::Raw, ParsedDecl::ColGap),
        "border-width" => {
            let mut it = v.split_ascii_whitespace();
            match (it.next(), it.next()) {
                (Some(a), None) => {
                    parse_css_border_width(a).map_or(ParsedDecl::Raw, ParsedDecl::BorderWidth)
                }
                _ => ParsedDecl::Raw,
            }
        }
        "border-top-width" | "border-block-start-width" => {
            parse_css_border_width(v).map_or(ParsedDecl::Raw, ParsedDecl::BorderTopWidth)
        }
        "border-right-width" | "border-inline-end-width" => {
            parse_css_border_width(v).map_or(ParsedDecl::Raw, ParsedDecl::BorderRightWidth)
        }
        "border-bottom-width" | "border-block-end-width" => {
            parse_css_border_width(v).map_or(ParsedDecl::Raw, ParsedDecl::BorderBottomWidth)
        }
        "border-left-width" | "border-inline-start-width" => {
            parse_css_border_width(v).map_or(ParsedDecl::Raw, ParsedDecl::BorderLeftWidth)
        }
        "border-radius" => {
            if v.as_bytes().contains(&b'/') || v.as_bytes().contains(&b'(') {
                ParsedDecl::Raw
            } else {
                let mut sizes: Vec<CssSize> = Vec::with_capacity(4);
                let mut ok = true;
                for tok in v.split_ascii_whitespace() {
                    if let Some(sz) = parse_css_corner_radius(tok) {
                        sizes.push(sz);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    ParsedDecl::Raw
                } else {
                    match sizes.as_slice() {
                        [a] => ParsedDecl::BorderRadius(*a),
                        [a, b] => ParsedDecl::BorderRadiusQuad(Box::new([*a, *b, *a, *b])),
                        [a, b, c] => ParsedDecl::BorderRadiusQuad(Box::new([*a, *b, *c, *b])),
                        [a, b, c, d] => ParsedDecl::BorderRadiusQuad(Box::new([*a, *b, *c, *d])),
                        _ => ParsedDecl::Raw,
                    }
                }
            }
        }
        "border-top-left-radius" | "border-start-start-radius" => {
            parse_single_corner_decl(0, v)
        }
        "border-top-right-radius" | "border-start-end-radius" => {
            parse_single_corner_decl(1, v)
        }
        "border-bottom-right-radius" | "border-end-end-radius" => {
            parse_single_corner_decl(2, v)
        }
        "border-bottom-left-radius" | "border-end-start-radius" => {
            parse_single_corner_decl(3, v)
        }
        "container-type" => parse_container_type(&v.to_ascii_lowercase())
            .map_or(ParsedDecl::Raw, ParsedDecl::ContainerType),
        "container-name" => parse_container_name(v)
            .map_or(ParsedDecl::Raw, |opt| {
                ParsedDecl::ContainerName(opt.map(String::into_boxed_str))
            }),
        _ => ParsedDecl::Raw,
    }
}

fn parse_css_corner_radius(tok: &str) -> Option<CssSize> {
    if let Some(p) = tok
        .strip_suffix('%')
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|n| n.is_finite())
    {
        Some(CssSize::Pct(p.max(0.0)))
    } else {
        parse_css_len(tok).map(CssSize::Len)
    }
}

fn parse_single_corner_decl(corner_idx: u8, v: &str) -> ParsedDecl {
    if v.as_bytes().contains(&b'/') || v.as_bytes().contains(&b'(') {
        return ParsedDecl::Raw;
    }
    let mut it = v.split_ascii_whitespace();
    match (it.next(), it.next()) {
        (Some(a), None) => parse_css_corner_radius(a)
            .map_or(ParsedDecl::Raw, |sz| ParsedDecl::BorderCornerRadius(corner_idx, sz)),
        _ => ParsedDecl::Raw,
    }
}

fn css_len_uses_cq(l: CssLen) -> bool {
    matches!(l, CssLen::Cqw(_) | CssLen::Cqh(_) | CssLen::Cqmin(_) | CssLen::Cqmax(_))
}

fn css_size_uses_cq(s: CssSize) -> bool {
    matches!(s, CssSize::Len(l) if css_len_uses_cq(l))
}

fn parsed_decl_uses_cq_unit(p: &ParsedDecl) -> bool {
    match p {
        ParsedDecl::LineHeightLen(l)
        | ParsedDecl::FontSize(l)
        | ParsedDecl::RowGap(l)
        | ParsedDecl::ColGap(l)
        | ParsedDecl::BorderWidth(l)
        | ParsedDecl::BorderTopWidth(l)
        | ParsedDecl::BorderRightWidth(l)
        | ParsedDecl::BorderBottomWidth(l)
        | ParsedDecl::BorderLeftWidth(l) => css_len_uses_cq(*l),
        ParsedDecl::Gap(a, b) | ParsedDecl::BorderSpacing(a, b) => {
            css_len_uses_cq(*a) || css_len_uses_cq(*b)
        }
        ParsedDecl::Width(s)
        | ParsedDecl::Height(s)
        | ParsedDecl::MinWidth(s)
        | ParsedDecl::MaxWidth(s)
        | ParsedDecl::MinHeight(s)
        | ParsedDecl::MaxHeight(s)
        | ParsedDecl::FlexBasis(s)
        | ParsedDecl::Top(s)
        | ParsedDecl::Right(s)
        | ParsedDecl::Bottom(s)
        | ParsedDecl::Left(s)
        | ParsedDecl::MarginTop(s)
        | ParsedDecl::MarginRight(s)
        | ParsedDecl::MarginBottom(s)
        | ParsedDecl::MarginLeft(s)
        | ParsedDecl::PaddingTop(s)
        | ParsedDecl::PaddingRight(s)
        | ParsedDecl::PaddingBottom(s)
        | ParsedDecl::PaddingLeft(s)
        | ParsedDecl::BorderRadius(s)
        | ParsedDecl::BorderCornerRadius(_, s) => css_size_uses_cq(*s),
        ParsedDecl::MarginQuad(q)
        | ParsedDecl::PaddingQuad(q)
        | ParsedDecl::BorderRadiusQuad(q) => q.iter().copied().any(css_size_uses_cq),
        _ => false,
    }
}

fn parse_single_decl(part: &str) -> Option<Decl> {
    let (prop, raw_val) = part.split_once(':')?;
    let prop_raw = prop.trim();
    if prop_raw.is_empty() {
        return None;
    }
    let is_custom = prop_raw.starts_with("--");
    let prop = if is_custom {
        prop_raw.to_string()
    } else {
        prop_raw.to_ascii_lowercase()
    };
    let mut val = raw_val.trim();
    let mut important = false;
    if let Some(stripped) = val.strip_suffix("!important") {
        important = true;
        val = stripped.trim();
    } else if let Some(stripped) = strip_suffix_ascii_ci(val, "!important") {
        important = true;
        val = stripped.trim();
    }
    if is_custom || !val.is_empty() {
        let parsed = if is_custom {
            ParsedDecl::Raw
        } else {
            pre_parse_decl(&prop, val)
        };
        let stored_val = if !is_custom
            && !matches!(parsed, ParsedDecl::Raw)
            && !contains_ascii_ci(val.as_bytes(), b"var(")
        {
            String::new()
        } else {
            val.to_string()
        };
        Some(Decl {
            prop,
            val: stored_val,
            important,
            parsed,
        })
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_style_body(
    body: &str,
    parent_selectors: &[String],
    media: Option<&str>,
    current_layer: Option<&str>,
    container_query: Option<&(Option<String>, String)>,
    base_url: Option<&ParsedUrl>,
    sheet: &mut CssSheet,
    rec_depth: usize,
) {
    if !body.as_bytes().contains(&b'{') || rec_depth >= MAX_CSS_DEPTH {
        let decls = parse_decls(body);
        push_style_rule(
            parent_selectors,
            decls,
            media,
            current_layer,
            container_query,
            base_url,
            sheet,
        );
        return;
    }
    let b = body.as_bytes();
    let mut i = 0usize;
    let mut pending_decls: Vec<Decl> = Vec::new();
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let stmt_start = i;
        let mut quote: Option<u8> = None;
        let mut parens = 0i32;
        let mut brackets = 0i32;
        while i < b.len() {
            if b[i] == b'\\' {
                i = next_after_escape(body, i);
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
                b'{' | b';' if parens == 0 && brackets == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if i >= b.len() || b[i] == b';' {
            let chunk = &body[stmt_start..i];
            if let Some(d) = parse_single_decl(chunk) {
                pending_decls.push(d);
            }
            if i < b.len() {
                i += 1;
            }
            continue;
        }
        if !pending_decls.is_empty() {
            let flushed = std::mem::take(&mut pending_decls);
            push_style_rule(
                parent_selectors,
                flushed,
                media,
                current_layer,
                container_query,
                base_url,
                sheet,
            );
        }
        let nested_header = body[stmt_start..i].trim();
        let nested_body_start = i + 1;
        let mut depth = 1usize;
        quote = None;
        parens = 0;
        brackets = 0;
        i += 1;
        while i < b.len() && depth > 0 {
            if b[i] == b'\\' {
                i = next_after_escape(body, i);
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
                b'{' if parens == 0 && brackets == 0 => depth += 1,
                b'}' if parens == 0 && brackets == 0 => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        let nested_body_end = if depth == 0 { i - 1 } else { i };
        let nested_body = &body[nested_body_start..nested_body_end];
        if let Some(cond) = parse_at_rule_rest(nested_header, "@media") {
            let combined = combine_media_queries(media, cond);
            parse_style_body(
                nested_body,
                parent_selectors,
                Some(&combined),
                current_layer,
                container_query,
                base_url,
                sheet,
                rec_depth + 1,
            );
        } else if let Some(cond) = parse_at_rule_rest(nested_header, "@supports") {
            if supports_condition_matches(cond, 0) {
                parse_style_body(
                    nested_body,
                    parent_selectors,
                    media,
                    current_layer,
                    container_query,
                    base_url,
                    sheet,
                    rec_depth + 1,
                );
            }
        } else if let Some(cond) = parse_at_rule_rest(nested_header, "@container") {
            let combined_cq = combine_container_queries(container_query, extract_container_query(cond));
            parse_style_body(
                nested_body,
                parent_selectors,
                media,
                current_layer,
                Some(&combined_cq),
                base_url,
                sheet,
                rec_depth + 1,
            );
        } else if let Some(layer_name) = parse_layer_header(nested_header) {
            let full = if layer_name.is_empty() {
                qualify_layer(current_layer, &next_anon_layer_name())
            } else {
                qualify_layer(current_layer, layer_name)
            };
            register_layer(&mut sheet.layer_order, &full);
            parse_style_body(
                nested_body,
                parent_selectors,
                media,
                Some(&full),
                container_query,
                base_url,
                sheet,
                rec_depth + 1,
            );
        } else if nested_header.starts_with('@') {
            continue;
        } else {
            let nested_selectors = resolve_nested_selectors(parent_selectors, nested_header);
            if !nested_selectors.is_empty() {
                parse_style_body(
                    nested_body,
                    &nested_selectors,
                    media,
                    current_layer,
                    container_query,
                    base_url,
                    sheet,
                    rec_depth + 1,
                );
            }
        }
    }
    if !pending_decls.is_empty() {
        push_style_rule(
            parent_selectors,
            pending_decls,
            media,
            current_layer,
            container_query,
            base_url,
            sheet,
        );
    }
}

fn parse_block(
    src: &str,
    media: Option<&str>,
    current_layer: Option<&str>,
    container_query: Option<&(Option<String>, String)>,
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
            if b[i] == b'\\' {
                i = next_after_escape(src, i);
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
            if b[i] == b'\\' {
                i = next_after_escape(src, i);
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
                b'{' if parens == 0 && brackets == 0 => depth += 1,
                b'}' if parens == 0 && brackets == 0 => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        let body_end = if depth == 0 { i - 1 } else { i };
        let body = &src[body_start..body_end];
        if let Some(cond) = parse_at_rule_rest(header, "@media") {
            let combined = combine_media_queries(media, cond);
            parse_block(
                body,
                Some(&combined),
                current_layer,
                container_query,
                base_url,
                sheet,
                rec_depth + 1,
            );
        } else if header.eq_ignore_ascii_case("@font-face") {
            if let Some(ff) = parse_font_face(body) {
                sheet.font_faces.push(ff);
            }
        } else if let Some(layer_name) = parse_layer_header(header) {
            let full = if layer_name.is_empty() {
                qualify_layer(current_layer, &next_anon_layer_name())
            } else {
                qualify_layer(current_layer, layer_name)
            };
            register_layer(&mut sheet.layer_order, &full);
            parse_block(
                body,
                media,
                Some(&full),
                container_query,
                base_url,
                sheet,
                rec_depth + 1,
            );
        } else if let Some(cond) = parse_at_rule_rest(header, "@supports") {
            if supports_condition_matches(cond, 0) {
                parse_block(
                    body,
                    media,
                    current_layer,
                    container_query,
                    base_url,
                    sheet,
                    rec_depth + 1,
                );
            }
        } else if let Some(cond) = parse_at_rule_rest(header, "@container") {
            let combined_cq = combine_container_queries(container_query, extract_container_query(cond));
            parse_block(
                body,
                media,
                current_layer,
                Some(&combined_cq),
                base_url,
                sheet,
                rec_depth + 1,
            );
        } else if let Some(prop_name) = parse_at_rule_rest(header, "@property") {
            if prop_name.starts_with("--") && !prop_name.contains(char::is_whitespace) {
                if let Some(init_val) = parse_property_initial_value(body) {
                    if init_val.len() <= MAX_CSS_VAR_LEN {
                        sheet.property_initials.push((prop_name.to_string(), init_val));
                    }
                }
            }
        } else if header.starts_with('@') {
            continue;
        } else {
            let selectors: Vec<String> = split_top_level(header, ',')
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !selectors.is_empty() {
                parse_style_body(
                    body,
                    &selectors,
                    media,
                    current_layer,
                    container_query,
                    base_url,
                    sheet,
                    rec_depth + 1,
                );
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
    let mut paren_closes: Option<Vec<u32>> = None;
    let mut out = String::with_capacity(val.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut changed = false;
    while i < b.len() {
        if b[i] == b'\\' {
            let end = next_after_escape(val, i);
            out.push_str(&val[i..end]);
            i = end;
            continue;
        }
        if let Some(q) = quote {
            let ch = val[i..].chars().next().unwrap();
            out.push(ch);
            if b[i] == q {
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
    for part in split_decls(body) {
        let Some((raw_prop, raw_val)) = part.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim().to_ascii_lowercase();
        let mut val = raw_val.trim();
        if let Some(stripped) = strip_suffix_ascii_ci(val, "!important") {
            val = stripped.trim();
        }
        if val.is_empty() {
            continue;
        }
        match prop.as_str() {
            "font-family" => {
                let first = split_top_level(val, ',').into_iter().next().unwrap_or("");
                family = unquote(first.trim()).to_string();
            }
            "font-weight" => {
                if let Some(w) = parse_font_weight(val)
                    .or_else(|| val.split_whitespace().find_map(parse_font_weight))
                {
                    font_weight = w;
                }
            }
            "font-style" => {
                let sl = val.to_ascii_lowercase();
                italic = sl.contains("italic") || sl.contains("oblique");
            }
            "unicode-range" => {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    unicode_range = Some(trimmed.to_string());
                }
            }
            "src" => {
                for entry in split_top_level(val, ',') {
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
        if let Some(d) = parse_single_decl(part) {
            out.push(d);
        }
    }
    out
}

pub fn parse_raw_decls(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in split_decls(src) {
        let Some((prop, raw_val)) = part.split_once(':') else { continue };
        let prop_raw = prop.trim();
        if prop_raw.is_empty() { continue; }
        let is_custom = prop_raw.starts_with("--");
        let prop = if is_custom { prop_raw.to_string() } else { prop_raw.to_ascii_lowercase() };
        let mut val = raw_val.trim();
        if let Some(stripped) = val.strip_suffix("!important") {
            val = stripped.trim();
        } else if let Some(stripped) = strip_suffix_ascii_ci(val, "!important") {
            val = stripped.trim();
        }
        if is_custom || !val.is_empty() {
            out.push((prop, val.to_string()));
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
            i = next_after_escape(src, i);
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
            if b[i] == b'\\' {
                i = next_after_escape(src, i);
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
            i = next_after_escape(s, i);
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

fn compute_paren_closes(s: &str) -> Vec<u32> {
    let b = s.as_bytes();
    let mut stack: Vec<usize> = Vec::new();
    let mut closes: Vec<u32> = vec![u32::MAX; b.len()];
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i = next_after_escape(s, i);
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
                    closes[open] = i as u32;
                }
            }
            _ => {}
        }
        i += 1;
    }
    closes
}

fn lookup_in_paren_map(
    closes: &[u32],
    open_idx: usize,
    end_bound: usize,
) -> Option<usize> {
    let c = *closes.get(open_idx)?;
    if c == u32::MAX {
        return None;
    }
    let c = c as usize;
    let content_start = open_idx + 1;
    (c >= content_start && c < end_bound).then_some(c - content_start)
}

fn lookup_matching_paren(
    root: &str,
    open_idx: usize,
    end_bound: usize,
    paren_closes: &mut Option<Vec<u32>>,
) -> Option<usize> {
    if let Some(closes) = paren_closes.as_deref() {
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
        form, fieldset, figure, figcaption, hr,
        dialog, details, search, menu, address, hgroup { display: block; }
        center { display: block; text-align: center; }
        head, script, style, meta, link, title, template, noscript { display: none; }
        annotation, annotation-xml { display: none; }
        table { display: table; text-align: left; }
        tr { display: table-row; }
        td, th { display: table-cell; padding: 4px 8px; }
        th { font-weight: bold; }
        li { display: list-item; }
        html { color: #111111; font-size: 16px; line-height: 1.45; }
        body { margin: 8px; }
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
        sup, sub { font-size: 75%; }
        button { display: inline-block; box-sizing: border-box; text-align: center; padding: 1px 6px; border: 1px solid #999999; border-radius: 4px; background-color: #efefef; cursor: pointer; }
        input { display: inline-block; box-sizing: border-box; padding: 4px 8px; border: 1px solid #888888; border-radius: 4px; background-color: #ffffff; cursor: text; }
        textarea { display: inline-block; box-sizing: border-box; padding: 6px 8px; border: 1px solid #888888; border-radius: 4px; background-color: #ffffff; cursor: text; }
        select { display: inline-block; box-sizing: border-box; }
        img { display: inline-block; }
        iframe { border: 1px solid #888888; }
        [hidden] { display: none; }
        dialog:not([open]) { display: none; }
        [popover]:not(:popover-open) { display: none; }
        details:not([open]) > :not(summary) { display: none; }
        "#,
    )
}

fn cached_ua_stylesheet() -> &'static CssSheet {
    static UA: OnceLock<CssSheet> = OnceLock::new();
    UA.get_or_init(ua_stylesheet)
}

fn cached_ua_stylesheet_rc() -> Rc<CssSheet> {
    thread_local! {
        static UA_RC: Rc<CssSheet> = Rc::new(cached_ua_stylesheet().clone());
    }
    UA_RC.with(Rc::clone)
}

thread_local! {
    static ACTIVE_CQ_DIMS: std::cell::Cell<Option<(f32, f32)>> = std::cell::Cell::new(None);
    static CQ_UNIT_READ: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

#[inline]
fn mark_cq_unit_read() {
    CQ_UNIT_READ.with(|c| c.set(true));
}

struct CqReadTracker {
    prev: bool,
}

impl CqReadTracker {
    #[inline]
    fn enter() -> Self {
        let prev = CQ_UNIT_READ.with(|c| c.replace(false));
        Self { prev }
    }

    #[inline]
    fn finish(self) -> bool {
        let read = CQ_UNIT_READ.with(|c| c.replace(self.prev));
        std::mem::forget(self);
        read
    }
}

impl Drop for CqReadTracker {
    fn drop(&mut self) {
        CQ_UNIT_READ.with(|c| c.set(self.prev));
    }
}

#[allow(dead_code)]
struct ActiveCqGuard(Option<(f32, f32)>);

#[allow(dead_code)]
impl ActiveCqGuard {
    fn enter(cw: f32, ch: f32) -> Self {
        let prev = ACTIVE_CQ_DIMS.with(|c| c.replace(Some((cw, ch))));
        Self(prev)
    }
}

impl Drop for ActiveCqGuard {
    fn drop(&mut self) {
        ACTIVE_CQ_DIMS.with(|c| c.set(self.0));
    }
}

#[inline]
fn active_cq_width(vw: f32) -> f32 {
    mark_cq_unit_read();
    ACTIVE_CQ_DIMS.with(|c| c.get().map_or(vw, |(cw, _)| cw))
}

#[inline]
fn active_cq_height(vh: f32) -> f32 {
    mark_cq_unit_read();
    ACTIVE_CQ_DIMS.with(|c| c.get().map_or(vh, |(_, ch)| ch))
}

fn build_layer_map(sheets: &[&CssSheet]) -> HashMap<String, usize> {
    let mut merged_order: Vec<String> = Vec::new();
    for sheet in sheets {
        for name in &sheet.layer_order {
            register_layer(&mut merged_order, name);
        }
    }
    let mut map = HashMap::with_capacity(merged_order.len());
    for (idx, name) in merged_order.into_iter().enumerate() {
        map.insert(name, idx);
    }
    map
}

fn layer_rank(layer: Option<&str>, layer_map: &HashMap<String, usize>, unlayered: usize) -> usize {
    match layer {
        Some(name) => layer_map.get(name).copied().unwrap_or(0),
        None => unlayered,
    }
}

#[cfg(test)]
fn split_pseudo_element(sel: &str) -> (&str, Option<PseudoEl>) {
    let s = sel.trim();
    for (suffix, kind) in [
        ("::before", PseudoEl::Before),
        (":before", PseudoEl::Before),
        ("::after", PseudoEl::After),
        (":after", PseudoEl::After),
    ] {
        if let Some(base) = strip_suffix_ascii_ci(s, suffix) {
            let base = base.trim();
            let base = if base.is_empty() { "*" } else { base };
            return (base, Some(kind));
        }
    }
    (s, None)
}

fn resolve_decl_val<'a>(val: &'a str, vars: &CssVars) -> Option<Cow<'a, str>> {
    if contains_ascii_ci(val.as_bytes(), b"var(") {
        resolve_vars(val, vars, 0).map(Cow::Owned)
    } else {
        Some(Cow::Borrowed(val))
    }
}

fn format_svg_paint_color(c: Color) -> String {
    if c.a == 0 {
        "none".to_string()
    } else if c.a == 255 {
        c.to_hex()
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a)
    }
}

pub(crate) fn split_svg_paint<'a>(val: &'a str) -> (Cow<'a, str>, Option<f32>) {
    let t = val.trim();
    if t.is_empty()
        || t.eq_ignore_ascii_case("none")
        || t.eq_ignore_ascii_case("currentcolor")
        || strip_prefix_ascii_ci(t, "url(").is_some()
    {
        return (Cow::Borrowed(t), None);
    }
    if let Some(c) = parse_color(t) {
        if c.a == 0 {
            return (Cow::Borrowed("none"), None);
        }
        if c.a < 255 {
            return (Cow::Owned(c.to_hex()), Some(c.a as f32 / 255.0));
        }
        if t.starts_with('#') && t.len() == 7 {
            return (Cow::Borrowed(t), None);
        }
        return (Cow::Owned(c.to_hex()), None);
    }
    (Cow::Borrowed(t), None)
}

fn parsed_color_to_svg_paint(pc: ParsedColor, dark: bool) -> String {
    match pc {
        ParsedColor::CurrentColor => "currentColor".to_string(),
        ParsedColor::Static(_) | ParsedColor::LightDark(_, _) => {
            format_svg_paint_color(pc.resolve(Color::BLACK, dark))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_parsed_decl(
    st: &mut ComputedStyle,
    d: &Decl,
    parent_style: &ComputedStyle,
    dark: bool,
    elem_em: f32,
    root_fs: f32,
    vw: f32,
    vh: f32,
    cw: f32,
    ch: f32,
) -> bool {
    match &d.parsed {
        ParsedDecl::Raw => return false,
        ParsedDecl::CssWide(kw) => match kw {
            CssWideKw::Inherit => copy_prop(st, &d.prop, parent_style),
            CssWideKw::Initial => {
                let def = ComputedStyle::default();
                copy_prop(st, &d.prop, &def);
            }
            CssWideKw::Unset | CssWideKw::Revert | CssWideKw::RevertLayer => {
                if is_inherited_prop(&d.prop) {
                    copy_prop(st, &d.prop, parent_style);
                } else {
                    let def = ComputedStyle::default();
                    copy_prop(st, &d.prop, &def);
                }
            }
        },
        ParsedDecl::Display(v) => {
            st.display = *v;
            st.webkit_box = false;
        }
        ParsedDecl::WebkitBoxDisplay(v) => {
            st.display = *v;
            st.webkit_box = true;
        }
        ParsedDecl::Position(v) => st.position = *v,
        ParsedDecl::Float(v) => st.float = *v,
        ParsedDecl::Clear(v) => st.clear = *v,
        ParsedDecl::Overflow(ox, oy) => {
            st.overflow_x = *ox;
            st.overflow_y = *oy;
        }
        ParsedDecl::OverflowX(ox) => st.overflow_x = *ox,
        ParsedDecl::OverflowY(oy) => st.overflow_y = *oy,
        ParsedDecl::Visibility(v) => st.visibility = *v,
        ParsedDecl::ObjectFit(v) => st.object_fit = *v,
        ParsedDecl::TextOverflowEllipsis(b) => st.text_overflow_ellipsis = *b,
        ParsedDecl::BoxSizingBorder(b) => st.box_sizing_border = *b,
        ParsedDecl::FlexDirection(v) => st.flex_dir = *v,
        ParsedDecl::FlexWrap(b) => st.flex_wrap = *b,
        ParsedDecl::JustifyContent(v) => st.justify = *v,
        ParsedDecl::AlignItems(v) => st.align = *v,
        ParsedDecl::AlignSelf(v) => st.align_self = *v,
        ParsedDecl::TextAlign(v) => st.text_align = *v,
        ParsedDecl::TextDeco(v) => st.text_deco = *v,
        ParsedDecl::WhiteSpace(v) => st.white_space = *v,
        ParsedDecl::ListStyleNone(b) => st.list_style_none = *b,
        ParsedDecl::FontItalic(b) => st.font_italic = *b,
        ParsedDecl::FontWeight(w) => {
            st.font_weight = *w;
            st.font_bold = *w >= 600;
        }
        ParsedDecl::Cursor(v) => st.cursor = *v,
        ParsedDecl::BgRepeat(v) => st.background_repeat = *v,
        ParsedDecl::ZIndex(z) => st.z_index = *z,
        ParsedDecl::Opacity(o) => st.opacity = *o,
        ParsedDecl::FlexGrow(g) => st.flex_grow = *g,
        ParsedDecl::FlexShrink(s) => st.flex_shrink = *s,
        ParsedDecl::Order(o) => st.order = *o,
        ParsedDecl::AspectRatio(r) => st.aspect_ratio = *r,
        ParsedDecl::LineHeightNum(m) => st.line_height = *m,
        ParsedDecl::LineHeightLen(l) => {
            let px = l.resolve(elem_em, root_fs, vw, vh, cw, ch);
            st.line_height = (px / st.font_size.max(1.0)).clamp(0.8, 3.0);
        }
        ParsedDecl::Color(pc) => st.color = pc.resolve(parent_style.color, dark),
        ParsedDecl::ColorScheme(cs) => st.color_scheme = *cs,
        ParsedDecl::BgColor(pc) => st.background = pc.resolve(st.color, dark),
        ParsedDecl::BorderColor(pc) => {
            let c = pc.resolve(st.color, dark);
            st.border_colors = [c; 4];
            st.border_color = c;
        }
        ParsedDecl::Fill(pc) => {
            st.rare_mut().svg_fill = Some(parsed_color_to_svg_paint(*pc, dark));
        }
        ParsedDecl::Stroke(pc) => {
            st.rare_mut().svg_stroke = Some(parsed_color_to_svg_paint(*pc, dark));
        }
        ParsedDecl::FontSize(l) => {
            st.font_size = l.resolve(elem_em, root_fs, vw, vh, cw, ch).clamp(8.0, 96.0);
        }
        ParsedDecl::FontFamily(fams, mono) => {
            st.font_mono = *mono;
            st.font_family = Arc::clone(fams);
        }
        ParsedDecl::Width(sz) => {
            st.width = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.width_calc = None;
            }
        }
        ParsedDecl::Height(sz) => {
            st.height = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.height_calc = None;
            }
        }
        ParsedDecl::MinWidth(sz) => {
            st.min_width = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.min_width_calc = None;
            }
        }
        ParsedDecl::MaxWidth(sz) => {
            st.max_width = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.max_width_calc = None;
            }
        }
        ParsedDecl::MinHeight(sz) => {
            st.min_height = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.min_height_calc = None;
            }
        }
        ParsedDecl::MaxHeight(sz) => {
            st.max_height = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.max_height_calc = None;
            }
        }
        ParsedDecl::FlexBasis(sz) => {
            st.flex_basis = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.flex_basis_calc = None;
            }
        }
        ParsedDecl::Top(sz) => {
            st.top = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.top_calc = None;
            }
        }
        ParsedDecl::Right(sz) => {
            st.right = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.right_calc = None;
            }
        }
        ParsedDecl::Bottom(sz) => {
            st.bottom = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.bottom_calc = None;
            }
        }
        ParsedDecl::Left(sz) => {
            st.left = sz.resolve(elem_em, root_fs, vw, vh, cw, ch);
            if let Some(r) = st.rare.as_deref_mut() {
                r.left_calc = None;
            }
        }
        ParsedDecl::MarginTop(sz) => {
            st.margin.top = match sz {
                CssSize::Len(l) => l.resolve(elem_em, root_fs, vw, vh, cw, ch),
                _ => 0.0,
            };
        }
        ParsedDecl::MarginRight(sz) => match sz {
            CssSize::Auto => {
                st.margin_auto_right = true;
                st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
            }
            CssSize::Len(l) => {
                st.margin.right = l.resolve(elem_em, root_fs, vw, vh, cw, ch);
                st.margin_auto_right = false;
                st.margin_auto_x = false;
            }
            CssSize::Pct(_) => {}
        },
        ParsedDecl::MarginBottom(sz) => {
            st.margin.bottom = match sz {
                CssSize::Len(l) => l.resolve(elem_em, root_fs, vw, vh, cw, ch),
                _ => 0.0,
            };
        }
        ParsedDecl::MarginLeft(sz) => match sz {
            CssSize::Auto => {
                st.margin_auto_left = true;
                st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
            }
            CssSize::Len(l) => {
                st.margin.left = l.resolve(elem_em, root_fs, vw, vh, cw, ch);
                st.margin_auto_left = false;
                st.margin_auto_x = false;
            }
            CssSize::Pct(_) => {}
        },
        ParsedDecl::MarginQuad(quad) => {
            let [t, r, b, l] = **quad;
            let res = |sz: CssSize| match sz {
                CssSize::Len(len) => len.resolve(elem_em, root_fs, vw, vh, cw, ch),
                _ => 0.0,
            };
            let auto_l = matches!(l, CssSize::Auto);
            let auto_r = matches!(r, CssSize::Auto);
            st.margin = Edges {
                top: res(t),
                right: res(r),
                bottom: res(b),
                left: res(l),
            };
            st.margin_auto_left = auto_l;
            st.margin_auto_right = auto_r;
            st.margin_auto_x = auto_l && auto_r;
        }
        ParsedDecl::PaddingTop(sz) => {
            let (px, pct) = resolve_padding_css_size(*sz, elem_em, root_fs, vw, vh, cw, ch);
            st.padding.top = px;
            st.padding_pct.top = pct;
        }
        ParsedDecl::PaddingRight(sz) => {
            let (px, pct) = resolve_padding_css_size(*sz, elem_em, root_fs, vw, vh, cw, ch);
            st.padding.right = px;
            st.padding_pct.right = pct;
        }
        ParsedDecl::PaddingBottom(sz) => {
            let (px, pct) = resolve_padding_css_size(*sz, elem_em, root_fs, vw, vh, cw, ch);
            st.padding.bottom = px;
            st.padding_pct.bottom = pct;
        }
        ParsedDecl::PaddingLeft(sz) => {
            let (px, pct) = resolve_padding_css_size(*sz, elem_em, root_fs, vw, vh, cw, ch);
            st.padding.left = px;
            st.padding_pct.left = pct;
        }
        ParsedDecl::PaddingQuad(quad) => {
            let [t, r, b, l] = **quad;
            let (pt, qt) = resolve_padding_css_size(t, elem_em, root_fs, vw, vh, cw, ch);
            let (pr, qr) = resolve_padding_css_size(r, elem_em, root_fs, vw, vh, cw, ch);
            let (pb, qb) = resolve_padding_css_size(b, elem_em, root_fs, vw, vh, cw, ch);
            let (pl, ql) = resolve_padding_css_size(l, elem_em, root_fs, vw, vh, cw, ch);
            st.padding = Edges { top: pt, right: pr, bottom: pb, left: pl };
            st.padding_pct = Edges { top: qt, right: qr, bottom: qb, left: ql };
        }
        ParsedDecl::Gap(r, c) => {
            st.row_gap = r.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
            st.col_gap = c.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::RowGap(l) => {
            st.row_gap = l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::ColGap(l) => {
            st.col_gap = l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::BorderWidth(l) => {
            let w = l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
            st.border_width = Edges { top: w, right: w, bottom: w, left: w };
        }
        ParsedDecl::BorderTopWidth(l) => {
            st.border_width.top = l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::BorderRightWidth(l) => {
            st.border_width.right = l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::BorderBottomWidth(l) => {
            st.border_width.bottom = l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::BorderLeftWidth(l) => {
            st.border_width.left = l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::BorderRadius(sz) => {
            if let Some(cr) = resolve_css_corner_size(*sz, elem_em, root_fs, vw, vh, cw, ch) {
                st.border_radii = [cr; 4];
            }
        }
        ParsedDecl::BorderRadiusQuad(quad) => {
            for (i, sz) in quad.iter().enumerate() {
                if let Some(cr) = resolve_css_corner_size(*sz, elem_em, root_fs, vw, vh, cw, ch) {
                    st.border_radii[i] = cr;
                }
            }
        }
        ParsedDecl::BorderCornerRadius(idx, sz) => {
            if let Some(cr) = resolve_css_corner_size(*sz, elem_em, root_fs, vw, vh, cw, ch) {
                st.border_radii[*idx as usize] = cr;
            }
        }
        ParsedDecl::BorderCollapse(v) => st.border_collapse = *v,
        ParsedDecl::BorderSpacing(lx, ly) => {
            st.border_spacing_x = lx.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
            st.border_spacing_y = ly.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0);
        }
        ParsedDecl::LineClamp(n, is_std) => {
            st.line_clamp = *n;
            st.line_clamp_standard = *is_std;
        }
        ParsedDecl::WebkitBoxVertical(v) => st.webkit_box_vertical = *v,
        ParsedDecl::ContainerType(ct) => st.container_type = *ct,
        ParsedDecl::ContainerName(cn) => {
            if let Some(s) = cn.as_deref() {
                st.rare_mut().container_name = Some(String::from(s));
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.container_name = None;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn apply_decl_batch(
    st: &mut ComputedStyle,
    batch: &[&Decl],
    parent_style: &ComputedStyle,
    dark: bool,
    root_fs: f32,
    vw: f32,
    vh: f32,
    cw: f32,
    ch: f32,
) {
    let cq_tracker = CqReadTracker::enter();
    let mut probe_fs = st.font_size;
    let mut font_resolved: Vec<(usize, Option<Cow<'_, str>>)> = Vec::new();
    for (idx, d) in batch.iter().enumerate() {
        if d.prop == "font-size" {
            match d.parsed {
                ParsedDecl::FontSize(len) => {
                    probe_fs = len
                        .resolve(parent_style.font_size, root_fs, vw, vh, cw, ch)
                        .clamp(8.0, 96.0);
                    continue;
                }
                ParsedDecl::CssWide(kw) => {
                    probe_fs = match kw {
                        CssWideKw::Initial => 16.0,
                        CssWideKw::Inherit
                        | CssWideKw::Unset
                        | CssWideKw::Revert
                        | CssWideKw::RevertLayer => parent_style.font_size,
                    };
                    continue;
                }
                _ => {
                    let resolved = resolve_decl_val(&d.val, &st.vars);
                    if let Some(ref res) = resolved {
                        let vl = res.trim().to_ascii_lowercase();
                        if vl == "inherit"
                            || vl == "unset"
                            || vl == "revert"
                            || vl == "revert-layer"
                        {
                            probe_fs = parent_style.font_size;
                        } else if vl == "initial" {
                            probe_fs = 16.0;
                        } else if let Some(sz) =
                            parse_font_size_val(res, parent_style.font_size, root_fs, vw, vh)
                        {
                            probe_fs = sz;
                        }
                    }
                    font_resolved.push((idx, resolved));
                }
            }
        } else if d.prop == "font" {
            match d.parsed {
                ParsedDecl::CssWide(kw) => {
                    probe_fs = match kw {
                        CssWideKw::Initial => 16.0,
                        CssWideKw::Inherit
                        | CssWideKw::Unset
                        | CssWideKw::Revert
                        | CssWideKw::RevertLayer => parent_style.font_size,
                    };
                    continue;
                }
                _ => {
                    let resolved = resolve_decl_val(&d.val, &st.vars);
                    if let Some(ref res) = resolved {
                        let vl = res.trim().to_ascii_lowercase();
                        if vl == "inherit"
                            || vl == "unset"
                            || vl == "revert"
                            || vl == "revert-layer"
                        {
                            probe_fs = parent_style.font_size;
                        } else if vl == "initial" {
                            probe_fs = 16.0;
                        } else if let Some(pf) =
                            parse_font_shorthand(res, parent_style.font_size, root_fs, vw, vh)
                        {
                            probe_fs = pf.size;
                        }
                    }
                    font_resolved.push((idx, resolved));
                }
            }
        }
    }
    let mut probe_scheme = st.color_scheme;
    for d in batch {
        if d.prop == "color-scheme" {
            match d.parsed {
                ParsedDecl::ColorScheme(cs) => probe_scheme = cs,
                ParsedDecl::CssWide(kw) => {
                    probe_scheme = match kw {
                        CssWideKw::Initial => ColorScheme::Normal,
                        CssWideKw::Inherit
                        | CssWideKw::Unset
                        | CssWideKw::Revert
                        | CssWideKw::RevertLayer => parent_style.color_scheme,
                    };
                }
                _ => {
                    if let Some(res) = resolve_decl_val(&d.val, &st.vars) {
                        let vl = res.trim().to_ascii_lowercase();
                        if vl == "initial" {
                            probe_scheme = ColorScheme::Normal;
                        } else if matches!(
                            vl.as_str(),
                            "inherit" | "unset" | "revert" | "revert-layer"
                        ) {
                            probe_scheme = parent_style.color_scheme;
                        } else if let Some(cs) = parse_color_scheme(&res) {
                            probe_scheme = cs;
                        }
                    }
                }
            }
        } else if d.prop == "all" {
            if let Some(res) = resolve_decl_val(&d.val, &st.vars) {
                let vl = res.trim().to_ascii_lowercase();
                match vl.as_str() {
                    "initial" => probe_scheme = ColorScheme::Normal,
                    "inherit" | "unset" | "revert" | "revert-layer" => {
                        probe_scheme = parent_style.color_scheme;
                    }
                    _ => {}
                }
            }
        }
    }
    let eff_dark = probe_scheme.is_dark(dark);
    let elem_em = probe_fs;
    let mut font_cursor = 0usize;
    for (idx, d) in batch.iter().enumerate() {
        if d.prop.starts_with("--") {
            continue;
        }
        let em = if d.prop == "font-size" || d.prop == "font" {
            parent_style.font_size
        } else {
            elem_em
        };
        if apply_parsed_decl(st, d, parent_style, eff_dark, em, root_fs, vw, vh, cw, ch) {
            continue;
        }
        let resolved = if d.prop == "font-size" || d.prop == "font" {
            let cached = font_resolved.get(font_cursor).and_then(|(i, r)| {
                if *i == idx {
                    font_cursor += 1;
                    r.as_ref().map(|c| Cow::Borrowed(c.as_ref()))
                } else {
                    None
                }
            });
            let Some(r) = cached else {
                continue;
            };
            r
        } else {
            let Some(r) = resolve_decl_val(&d.val, &st.vars) else {
                continue;
            };
            r
        };
        apply_decl(st, &d.prop, &resolved, parent_style, eff_dark, em, root_fs, vw, vh);
    }
    if cq_tracker.finish() {
        st.uses_container_units = true;
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct InvalidationDescendants {
    pub classes: HashSet<String>,
    pub ids: HashSet<String>,
    pub tags: HashSet<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct InvalidationSet {
    pub affects_self: bool,
    pub whole_subtree: bool,
    pub affects_siblings: bool,
    pub sibling_descendants: bool,
    pub affects_ancestors: bool,
    pub descendants: Option<Box<InvalidationDescendants>>,
}

#[allow(dead_code)]
impl InvalidationSet {
    fn is_noop(&self) -> bool {
        !self.affects_self
            && !self.whole_subtree
            && !self.affects_siblings
            && !self.sibling_descendants
            && !self.affects_ancestors
            && !self.has_descendants()
    }

    fn has_descendants(&self) -> bool {
        self.descendants.as_ref().is_some_and(|d| {
            !d.classes.is_empty() || !d.ids.is_empty() || !d.tags.is_empty()
        })
    }

    fn descendants_mut(&mut self) -> &mut InvalidationDescendants {
        self.descendants.get_or_insert_with(Default::default)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct OwnedIndexedRule {
    pub(crate) sheet_idx: u16,
    pub(crate) rule_idx: u32,
    pub(crate) sel_idx: u16,
    pub(crate) spec: (u32, u32, u32),
    pub(crate) origin: u8,
    pub(crate) layer_ord: u16,
    pub(crate) source_order: u32,
    pub(crate) ancestor_bloom: u64,
    pub(crate) sel_flags: u16,
    pub(crate) uses_cq_units: bool,
    pub(crate) has_var_ref: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct OwnedRuleBucket {
    pub(crate) by_id: HashMap<String, Vec<OwnedIndexedRule>>,
    pub(crate) by_class: HashMap<String, Vec<OwnedIndexedRule>>,
    pub(crate) by_tag: HashMap<String, Vec<OwnedIndexedRule>>,
    pub(crate) universal: Vec<OwnedIndexedRule>,
    pub(crate) unlayered: u16,
}

#[derive(Clone, Copy)]
enum DeclSource {
    Main,
    OwnShadow,
    ParentShadow,
    OuterPart,
}

#[derive(Clone, Copy)]
struct MatchedDecl {
    key: (u8, u16, u32, u32, u32),
    order: (u32, u32),
    src: DeclSource,
    sheet_idx: u16,
    rule_idx: u32,
    sel_idx: u16,
    decl_idx: u32,
}

#[inline]
fn resolve_matched_decl<'a>(
    m: MatchedDecl,
    main: &'a CompiledStyleIndex,
    own_shadow: Option<&'a CompiledStyleIndex>,
    parent_shadow: Option<&'a CompiledStyleIndex>,
    outer_part: Option<&'a CompiledStyleIndex>,
) -> &'a Decl {
    let idx_ref = match m.src {
        DeclSource::Main => main,
        DeclSource::OwnShadow => own_shadow.unwrap(),
        DeclSource::ParentShadow => parent_shadow.unwrap(),
        DeclSource::OuterPart => outer_part.unwrap(),
    };
    &idx_ref.sheets[m.sheet_idx as usize].rules[m.rule_idx as usize].1.decls[m.decl_idx as usize]
}

#[inline]
fn push_matched_decls(
    rule: &Rule,
    ir: &OwnedIndexedRule,
    eff_origin: u8,
    unlayered: u16,
    src: DeclSource,
    out: &mut Vec<MatchedDecl>,
) {
    for (di, d) in rule.decls.iter().enumerate() {
        let (weight, lkey) = if d.important {
            match eff_origin {
                0 => (7u8, 0u16),
                3 => (6u8, unlayered.saturating_sub(ir.layer_ord)),
                2 => (5u8, unlayered.saturating_sub(ir.layer_ord)),
                _ => (4u8, unlayered.saturating_sub(ir.layer_ord)),
            }
        } else {
            match eff_origin {
                0 => (0u8, 0u16),
                3 => (1u8, ir.layer_ord),
                2 => (2u8, ir.layer_ord),
                _ => (3u8, ir.layer_ord),
            }
        };
        out.push(MatchedDecl {
            key: (weight, lkey, ir.spec.0, ir.spec.1, ir.spec.2),
            order: (ir.source_order, di as u32),
            src,
            sheet_idx: ir.sheet_idx,
            rule_idx: ir.rule_idx,
            sel_idx: ir.sel_idx,
            decl_idx: di as u32,
        });
    }
}

impl OwnedRuleBucket {
    fn is_empty(&self) -> bool {
        self.by_id.is_empty()
            && self.by_class.is_empty()
            && self.by_tag.is_empty()
            && self.universal.is_empty()
    }

    fn insert(&mut self, key: &SelectorKey, rule: OwnedIndexedRule) {
        match key {
            SelectorKey::Id(id) => self.by_id.entry(id.clone()).or_default().push(rule),
            SelectorKey::Class(cls) => self.by_class.entry(cls.clone()).or_default().push(rule),
            SelectorKey::Tag(tag) => {
                let tag_key = if tag.bytes().any(|b| b.is_ascii_uppercase()) {
                    tag.to_ascii_lowercase()
                } else {
                    tag.clone()
                };
                self.by_tag.entry(tag_key).or_default().push(rule);
            }
            SelectorKey::Universal => self.universal.push(rule),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_matches_where<'d, F>(
        &self,
        sheets: &[Rc<CssSheet>],
        doc: &Document,
        id: NodeId,
        e: &'d ElemData,
        state: &MatchState,
        anc_bloom: u64,
        author_origin_override: Option<u8>,
        src: DeclSource,
        seen_classes: &mut Vec<&'d str>,
        out: &mut Vec<MatchedDecl>,
        mut rule_filter: F,
    ) where
        F: FnMut(&Rule) -> bool,
    {
        let unlayered = self.unlayered;
        let mut visit = |bucket: &[OwnedIndexedRule]| {
            for ir in bucket {
                if (ir.ancestor_bloom & anc_bloom) != ir.ancestor_bloom {
                    continue;
                }
                let rule = &sheets[ir.sheet_idx as usize].rules[ir.rule_idx as usize].1;
                if !rule_filter(rule) {
                    continue;
                }
                let csel = &rule.compiled[ir.sel_idx as usize];
                if doc.matches_compiled(id, &csel.sel, state) {
                    let eff_origin = if ir.origin == 0 {
                        0
                    } else {
                        author_origin_override.unwrap_or(ir.origin)
                    };
                    push_matched_decls(rule, ir, eff_origin, unlayered, src, out);
                }
            }
        };
        if let Some(elem_id) = e.id() {
            if let Some(bucket) = self.by_id.get(elem_id) {
                visit(bucket);
            }
        }
        if !self.by_class.is_empty() {
            if let Some(cls_attr) = e.get_attr("class") {
                seen_classes.clear();
                for cls in cls_attr.split_whitespace() {
                    if seen_classes.contains(&cls) {
                        continue;
                    }
                    seen_classes.push(cls);
                    if let Some(bucket) = self.by_class.get(cls) {
                        visit(bucket);
                    }
                }
            }
        }
        if !self.by_tag.is_empty() {
            let tag_key: Cow<'_, str> = if e.tag.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(e.tag.to_ascii_lowercase())
            } else {
                Cow::Borrowed(e.tag.as_str())
            };
            if let Some(bucket) = self.by_tag.get(tag_key.as_ref()) {
                visit(bucket);
            }
        }
        if !self.universal.is_empty() {
            visit(&self.universal);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_matches<'d>(
        &self,
        sheets: &[Rc<CssSheet>],
        doc: &Document,
        id: NodeId,
        e: &'d ElemData,
        state: &MatchState,
        anc_bloom: u64,
        author_origin_override: Option<u8>,
        src: DeclSource,
        seen_classes: &mut Vec<&'d str>,
        out: &mut Vec<MatchedDecl>,
    ) {
        self.collect_matches_where(
            sheets,
            doc,
            id,
            e,
            state,
            anc_bloom,
            author_origin_override,
            src,
            seen_classes,
            out,
            |_| true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn has_matching_rule_where<'d, F>(
        &self,
        sheets: &[Rc<CssSheet>],
        doc: &Document,
        id: NodeId,
        e: &'d ElemData,
        state: &MatchState,
        anc_bloom: u64,
        seen_classes: &mut Vec<&'d str>,
        mut ir_filter: F,
    ) -> bool
    where
        F: FnMut(&OwnedIndexedRule) -> bool,
    {
        let mut check_bucket = |bucket: &[OwnedIndexedRule]| -> bool {
            for ir in bucket {
                if !ir_filter(ir) {
                    continue;
                }
                if (ir.ancestor_bloom & anc_bloom) != ir.ancestor_bloom {
                    continue;
                }
                let rule = &sheets[ir.sheet_idx as usize].rules[ir.rule_idx as usize].1;
                let csel = &rule.compiled[ir.sel_idx as usize];
                if doc.matches_compiled(id, &csel.sel, state) {
                    return true;
                }
            }
            false
        };
        if let Some(elem_id) = e.id() {
            if let Some(bucket) = self.by_id.get(elem_id) {
                if check_bucket(bucket) {
                    return true;
                }
            }
        }
        if !self.by_class.is_empty() {
            if let Some(cls_attr) = e.get_attr("class") {
                seen_classes.clear();
                for cls in cls_attr.split_whitespace() {
                    if seen_classes.contains(&cls) {
                        continue;
                    }
                    seen_classes.push(cls);
                    if let Some(bucket) = self.by_class.get(cls) {
                        if check_bucket(bucket) {
                            return true;
                        }
                    }
                }
            }
        }
        if !self.by_tag.is_empty() {
            let tag_key: Cow<'_, str> = if e.tag.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(e.tag.to_ascii_lowercase())
            } else {
                Cow::Borrowed(e.tag.as_str())
            };
            if let Some(bucket) = self.by_tag.get(tag_key.as_ref()) {
                if check_bucket(bucket) {
                    return true;
                }
            }
        }
        if !self.universal.is_empty() && check_bucket(&self.universal) {
            return true;
        }
        false
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct CompiledStyleIndex {
    pub(crate) sheets: Vec<Rc<CssSheet>>,
    pub(crate) normal: OwnedRuleBucket,
    pub(crate) before: OwnedRuleBucket,
    pub(crate) after: OwnedRuleBucket,
    pub(crate) placeholder: OwnedRuleBucket,
    pub(crate) host_rules: Vec<OwnedIndexedRule>,
    pub(crate) slotted_rules: Vec<OwnedIndexedRule>,
    pub(crate) part_rules: Vec<OwnedIndexedRule>,
    pub(crate) container_rules: OwnedRuleBucket,
    pub(crate) universal_flags: u16,
    pub(crate) tag_flags: HashMap<String, u16>,
    pub(crate) class_flags: HashMap<String, u16>,
    pub(crate) has_has_selectors: bool,
    pub(crate) has_focus_within: bool,
    pub has_container_rules: bool,
    pub has_any_cq_unit_rules: bool,
    pub property_initials: Vec<(String, String)>,
    pub class_invalidations: HashMap<String, InvalidationSet>,
    pub id_invalidations: HashMap<String, InvalidationSet>,
    pub attr_invalidations: HashMap<String, InvalidationSet>,
    pub state_invalidations: [InvalidationSet; 3],
}

fn compound_has_host_pseudo(comp: &SimpleCompound) -> bool {
    comp.pseudos.iter().any(|p| {
        let name = p.split('(').next().unwrap_or(p);
        name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("host-context")
    })
}

fn sel_targets_host(sel: &CompiledSelector) -> bool {
    (sel.sel_flags & SEL_FLAG_HOST) != 0
        && sel.parts.last().is_some_and(|(_, comp)| compound_has_host_pseudo(comp))
}

fn record_inval_effect(
    inval: &mut InvalidationSet,
    k: usize,
    parts: &[(Option<char>, SimpleCompound)],
    force_whole_subtree: bool,
    force_ancestors: bool,
    force_siblings: bool,
) {
    if force_ancestors {
        inval.affects_ancestors = true;
        if force_siblings {
            inval.affects_siblings = true;
        }
        if k + 1 < parts.len() {
            inval.whole_subtree = true;
        }
        return;
    }
    if force_whole_subtree {
        inval.whole_subtree = true;
        return;
    }
    let n = parts.len();
    if k + 1 >= n {
        inval.affects_self = true;
        return;
    }
    let first_comb = parts[k + 1].0.unwrap_or(' ');
    if matches!(first_comb, '+' | '~') {
        inval.affects_siblings = true;
        if (k + 2..n).any(|j| matches!(parts[j].0, Some(' ' | '>'))) {
            inval.sibling_descendants = true;
        }
    } else {
        let subject = &parts[n - 1].1;
        if let Some(ref sid) = subject.id {
            if !sid.is_empty() {
                inval.descendants_mut().ids.insert(sid.clone());
                return;
            }
        }
        if let Some(cls) = subject.classes.first() {
            if !cls.is_empty() {
                inval.descendants_mut().classes.insert(cls.clone());
                return;
            }
        }
        if let Some(ref tag) = subject.tag {
            if tag != "*" && !tag.is_empty() {
                inval.descendants_mut().tags.insert(tag.to_ascii_lowercase());
                return;
            }
        }
        inval.whole_subtree = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn record_compound_invalidations(
    idx: &mut CompiledStyleIndex,
    comp: &SimpleCompound,
    k: usize,
    outer_parts: &[(Option<char>, SimpleCompound)],
    force_whole_subtree: bool,
    force_ancestors: bool,
    force_siblings: bool,
    depth: usize,
) {
    if depth >= 6 {
        return;
    }
    if let Some(ref id_val) = comp.id {
        if !id_val.is_empty() {
            let entry = idx.id_invalidations.entry(id_val.clone()).or_default();
            record_inval_effect(
                entry,
                k,
                outer_parts,
                force_whole_subtree,
                force_ancestors,
                force_siblings,
            );
        }
    }
    for cls in &comp.classes {
        if !cls.is_empty() {
            let entry = idx.class_invalidations.entry(cls.clone()).or_default();
            record_inval_effect(
                entry,
                k,
                outer_parts,
                force_whole_subtree,
                force_ancestors,
                force_siblings,
            );
        }
    }
    for (attr_name, _, _, _) in &comp.attrs {
        if !attr_name.is_empty() {
            let low = attr_name.to_ascii_lowercase();
            let entry = idx.attr_invalidations.entry(low).or_default();
            record_inval_effect(
                entry,
                k,
                outer_parts,
                force_whole_subtree,
                force_ancestors,
                force_siblings,
            );
        }
    }
    for pseudo in &comp.pseudos {
        let (name_raw, arg) = match pseudo.find('(') {
            Some(pos) => (&pseudo[..pos], pseudo.strip_suffix(')').map(|s| &s[pos + 1..])),
            None => (pseudo.as_str(), None),
        };
        let pname = name_raw.to_ascii_lowercase();
        match pname.as_str() {
            "hover" => record_inval_effect(
                &mut idx.state_invalidations[0],
                k,
                outer_parts,
                force_whole_subtree,
                force_ancestors,
                force_siblings,
            ),
            "focus" | "focus-visible" => record_inval_effect(
                &mut idx.state_invalidations[1],
                k,
                outer_parts,
                force_whole_subtree,
                force_ancestors,
                force_siblings,
            ),
            "focus-within" => {
                idx.has_focus_within = true;
                record_inval_effect(
                    &mut idx.state_invalidations[1],
                    k,
                    outer_parts,
                    force_whole_subtree,
                    force_ancestors,
                    force_siblings,
                );
            }
            "active" => record_inval_effect(
                &mut idx.state_invalidations[2],
                k,
                outer_parts,
                force_whole_subtree,
                force_ancestors,
                force_siblings,
            ),
            "has" => {
                if let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                    for raw_rel in split_top_level(inner, ',') {
                        let rel = raw_rel.trim();
                        if rel.is_empty() {
                            continue;
                        }
                        let has_sib = rel.starts_with('+') || rel.starts_with('~');
                        let anchored = format!(":scope {rel}");
                        for sub in compile_selector_list(&anchored) {
                            for (_, sub_comp) in &sub.parts {
                                record_compound_invalidations(
                                    idx,
                                    sub_comp,
                                    k,
                                    outer_parts,
                                    force_whole_subtree,
                                    true,
                                    force_siblings || has_sib,
                                    depth + 1,
                                );
                            }
                        }
                    }
                }
            }
            "host" => {
                if let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                    for sub in compile_selector_list(inner) {
                        for (_, sub_comp) in &sub.parts {
                            record_compound_invalidations(
                                idx,
                                sub_comp,
                                k,
                                outer_parts,
                                force_whole_subtree,
                                force_ancestors,
                                force_siblings,
                                depth + 1,
                            );
                        }
                    }
                }
            }
            "host-context" => {
                if let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                    for sub in compile_selector_list(inner) {
                        for (_, sub_comp) in &sub.parts {
                            record_compound_invalidations(
                                idx,
                                sub_comp,
                                k,
                                outer_parts,
                                true,
                                force_ancestors,
                                force_siblings,
                                depth + 1,
                            );
                        }
                    }
                }
            }
            "not" | "is" | "where" => {
                if let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                    let is_subject =
                        k + 1 >= outer_parts.len() && !force_ancestors && !force_whole_subtree;
                    for sub in compile_selector_list(inner) {
                        if is_subject && sub.parts.len() > 1 {
                            record_selector_parts_invalidations(
                                idx,
                                &sub.parts,
                                false,
                                depth + 1,
                            );
                        } else {
                            for (_, sub_comp) in &sub.parts {
                                record_compound_invalidations(
                                    idx,
                                    sub_comp,
                                    k,
                                    outer_parts,
                                    force_whole_subtree,
                                    force_ancestors,
                                    force_siblings,
                                    depth + 1,
                                );
                            }
                        }
                    }
                }
            }
            "nth-child" | "nth-last-child" => {
                if let Some(of_sel) = arg.and_then(split_nth_of_selector) {
                    for sub in compile_selector_list(of_sel) {
                        for (_, sub_comp) in &sub.parts {
                            record_compound_invalidations(
                                idx,
                                sub_comp,
                                k,
                                outer_parts,
                                force_whole_subtree,
                                force_ancestors,
                                true,
                                depth + 1,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn record_selector_parts_invalidations(
    idx: &mut CompiledStyleIndex,
    parts: &[(Option<char>, SimpleCompound)],
    force_whole_subtree: bool,
    depth: usize,
) {
    if depth >= 6 {
        return;
    }
    for (k, (_, comp)) in parts.iter().enumerate() {
        record_compound_invalidations(idx, comp, k, parts, force_whole_subtree, false, false, depth);
    }
}

#[allow(dead_code)]
impl CompiledStyleIndex {
    fn record_bucket_flags(&mut self, key: &SelectorKey, flags: u16) {
        if flags == 0 {
            return;
        }
        match key {
            SelectorKey::Universal => self.universal_flags |= flags,
            SelectorKey::Tag(tag) => {
                let tag_key = if tag.bytes().any(|b| b.is_ascii_uppercase()) {
                    tag.to_ascii_lowercase()
                } else {
                    tag.clone()
                };
                *self.tag_flags.entry(tag_key).or_insert(0) |= flags;
            }
            SelectorKey::Class(cls) => {
                *self.class_flags.entry(cls.clone()).or_insert(0) |= flags;
            }
            SelectorKey::Id(_) => {}
        }
    }

    fn bucket_flags_for(&self, tag_low: &str, e: &ElemData) -> u16 {
        let mut flags = self.universal_flags;
        if let Some(&tf) = self.tag_flags.get(tag_low) {
            flags |= tf;
        }
        if !self.class_flags.is_empty() {
            if let Some(cls_attr) = e.get_attr("class") {
                for cls in cls_attr.split_whitespace() {
                    if let Some(&cf) = self.class_flags.get(cls) {
                        flags |= cf;
                    }
                }
            }
        }
        flags
    }

    pub fn build(sheets: &[Rc<CssSheet>], dark: bool, vw: f32, vh: f32) -> Self {
        Self::build_with_ua(cached_ua_stylesheet_rc(), sheets, dark, vw, vh)
    }

    fn build_with_ua(ua: Rc<CssSheet>, sheets: &[Rc<CssSheet>], dark: bool, vw: f32, vh: f32) -> Self {
        let author_refs: Vec<&CssSheet> = sheets.iter().map(Rc::as_ref).collect();
        let layer_map = build_layer_map(&author_refs);
        let unlayered = layer_map.len().min(u16::MAX as usize) as u16;

        let mut all_sheets = Vec::with_capacity(sheets.len() + 1);
        all_sheets.push(ua);
        for s in sheets {
            if all_sheets.len() >= u16::MAX as usize {
                break;
            }
            all_sheets.push(Rc::clone(s));
        }

        let mut has_cq_property_initial = false;
        let mut property_initials = Vec::new();
        for s in sheets {
            for (k, v) in &s.property_initials {
                if str_contains_cq_unit(v) {
                    has_cq_property_initial = true;
                }
                property_initials.push((k.clone(), v.clone()));
            }
        }

        let mut idx = Self {
            sheets: all_sheets,
            normal: OwnedRuleBucket {
                unlayered,
                ..OwnedRuleBucket::default()
            },
            before: OwnedRuleBucket {
                unlayered,
                ..OwnedRuleBucket::default()
            },
            after: OwnedRuleBucket {
                unlayered,
                ..OwnedRuleBucket::default()
            },
            placeholder: OwnedRuleBucket {
                unlayered,
                ..OwnedRuleBucket::default()
            },
            container_rules: OwnedRuleBucket {
                unlayered,
                ..OwnedRuleBucket::default()
            },
            has_container_rules: has_cq_property_initial,
            has_any_cq_unit_rules: has_cq_property_initial,
            property_initials,
            ..Self::default()
        };

        let mut order = 0u32;
        let sheet_count = idx.sheets.len();
        for sheet_idx in 0..sheet_count {
            let origin = if sheet_idx == 0 { 0u8 } else { 1u8 };
            let sheet_rc = Rc::clone(&idx.sheets[sheet_idx]);
            for (rule_idx, (media, rule)) in sheet_rc.rules.iter().enumerate() {
                if let Some(m) = media {
                    if !media_matches(m, dark, vw, vh) {
                        continue;
                    }
                }
                let rank = if origin == 0 {
                    0u16
                } else {
                    layer_rank(rule.layer.as_deref(), &layer_map, unlayered as usize)
                        .min(u16::MAX as usize) as u16
                };
                let is_container = rule.container_query.is_some();
                let mut rule_uses_cq_units = false;
                let mut rule_has_var_ref = false;
                let mut rule_declares_container = false;
                for d in &rule.decls {
                    if !rule_uses_cq_units
                        && (str_contains_cq_unit(&d.val) || parsed_decl_uses_cq_unit(&d.parsed))
                    {
                        rule_uses_cq_units = true;
                    }
                    if !rule_has_var_ref && contains_ascii_ci(d.val.as_bytes(), b"var(") {
                        rule_has_var_ref = true;
                    }
                    if !rule_declares_container && origin != 0 {
                        match &d.parsed {
                            ParsedDecl::ContainerType(ct) if *ct != ContainerType::Normal => {
                                rule_declares_container = true;
                            }
                            ParsedDecl::Raw if d.prop == "container-type" => {
                                if !d.val.trim().eq_ignore_ascii_case("normal") {
                                    rule_declares_container = true;
                                }
                            }
                            ParsedDecl::Raw if d.prop == "container" => {
                                if let Some((_, type_part)) = d.val.split_once('/') {
                                    if !type_part.trim().eq_ignore_ascii_case("normal") {
                                        rule_declares_container = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !is_container && rule_uses_cq_units {
                    idx.has_any_cq_unit_rules = true;
                }
                if is_container || rule_uses_cq_units || rule_declares_container {
                    idx.has_container_rules = true;
                }
                for (sel_idx, csel) in rule.compiled.iter().enumerate() {
                    if sel_idx > u16::MAX as usize {
                        break;
                    }
                    let ir = OwnedIndexedRule {
                        sheet_idx: sheet_idx as u16,
                        rule_idx: rule_idx as u32,
                        sel_idx: sel_idx as u16,
                        spec: csel.spec,
                        origin,
                        layer_ord: rank,
                        source_order: order,
                        ancestor_bloom: csel.sel.ancestor_bloom,
                        sel_flags: csel.sel.sel_flags,
                        uses_cq_units: rule_uses_cq_units,
                        has_var_ref: rule_has_var_ref,
                    };
                    order = order.saturating_add(1);
                    if (ir.sel_flags & SEL_FLAG_HAS) != 0 {
                        idx.has_has_selectors = true;
                    }
                    match csel.pseudo {
                        Some(PseudoEl::Before) => {
                            if origin != 0 && !is_container {
                                idx.before.insert(&csel.sel.key, ir);
                                record_selector_parts_invalidations(&mut idx, &csel.sel.parts, false, 0);
                            }
                        }
                        Some(PseudoEl::After) => {
                            if origin != 0 && !is_container {
                                idx.after.insert(&csel.sel.key, ir);
                                record_selector_parts_invalidations(&mut idx, &csel.sel.parts, false, 0);
                            }
                        }
                        Some(PseudoEl::Placeholder) => {
                            if origin != 0 && !is_container {
                                idx.placeholder.insert(&csel.sel.key, ir);
                                record_selector_parts_invalidations(&mut idx, &csel.sel.parts, false, 0);
                            }
                        }
                        Some(PseudoEl::Slotted) => {
                            idx.slotted_rules.push(ir);
                            record_selector_parts_invalidations(&mut idx, &csel.sel.parts, true, 0);
                            for arg_sel in &csel.slotted_arg {
                                record_selector_parts_invalidations(&mut idx, &arg_sel.parts, false, 0);
                            }
                        }
                        Some(PseudoEl::Part) => {
                            idx.part_rules.push(ir);
                            record_selector_parts_invalidations(&mut idx, &csel.sel.parts, true, 0);
                        }
                        Some(PseudoEl::Other) => {}
                        None => {
                            record_selector_parts_invalidations(&mut idx, &csel.sel.parts, false, 0);
                            if sel_targets_host(&csel.sel) {
                                idx.host_rules.push(ir);
                            } else if is_container {
                                idx.container_rules.insert(&csel.sel.key, ir);
                                idx.record_bucket_flags(&csel.sel.key, ir.sel_flags);
                            } else {
                                idx.normal.insert(&csel.sel.key, ir);
                                idx.record_bucket_flags(&csel.sel.key, ir.sel_flags);
                            }
                        }
                    }
                }
            }
        }
        idx
    }

    fn build_from_refs(sheets: &[&CssSheet], dark: bool, vw: f32, vh: f32) -> Self {
        let rcs: Vec<Rc<CssSheet>> = sheets.iter().map(|s| Rc::new((*s).clone())).collect();
        Self::build(&rcs, dark, vw, vh)
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub struct IncrementalRestyleStats {
    pub restyled_nodes: usize,
    pub shared_siblings: usize,
    pub layout_dirty_nodes: usize,
    pub full_restyle: bool,
}

fn parent_or_shadow_host(doc: &Document, id: NodeId) -> Option<NodeId> {
    let node = doc.nodes.get(id.0)?;
    if let Some(p) = node.parent {
        return Some(p);
    }
    match node.kind {
        NodeKind::ShadowRoot { host, .. } => Some(host),
        _ => None,
    }
}

fn compute_state_affected(doc: &Document, state: &MatchState) -> HashSet<NodeId> {
    let mut set = HashSet::new();
    for start in [state.hovered, state.focused, state.active].into_iter().flatten() {
        let mut cur = Some(start);
        let mut steps = 0usize;
        while let Some(nid) = cur {
            if steps >= doc.nodes.len() || !set.insert(nid) {
                break;
            }
            steps += 1;
            cur = parent_or_shadow_host(doc, nid);
        }
    }
    set
}

fn is_sibling_share_excluded_tag(tag: &str) -> bool {
    matches!(
        tag,
        "html"
            | "input"
            | "select"
            | "textarea"
            | "option"
            | "optgroup"
            | "fieldset"
            | "form"
            | "button"
            | "progress"
            | "details"
            | "dialog"
    )
}

fn is_dom_empty(doc: &Document, id: NodeId) -> bool {
    doc.nodes[id.0].children.iter().all(|&c| match &doc.nodes[c.0].kind {
        NodeKind::Comment(_) => true,
        NodeKind::Text(t) => t.is_empty(),
        _ => false,
    })
}

fn hash_sibling_attrs(tag_low: &str, e: &ElemData) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(tag_low.as_bytes());
    if let Some(ref ns) = e.ns {
        mix(ns.as_bytes());
    }
    for (k, v) in &e.attrs {
        mix(k.as_bytes());
        mix(v.as_bytes());
    }
    h
}

fn css_vars_eq(a: &CssVars, b: &CssVars) -> bool {
    if a.ptr_eq(b) {
        return true;
    }
    if a.len() != b.len() {
        return false;
    }
    a.iter().all(|(k, v)| b.get(k).is_some_and(|bv| bv == v))
}

fn resolve_css_corner_size(
    sz: CssSize,
    elem_em: f32,
    root_fs: f32,
    vw: f32,
    vh: f32,
    cw: f32,
    ch: f32,
) -> Option<CssCornerRadius> {
    match sz {
        CssSize::Pct(p) => Some(CssCornerRadius::Pct(p.max(0.0))),
        CssSize::Len(l) => Some(CssCornerRadius::Px(
            l.resolve(elem_em, root_fs, vw, vh, cw, ch).max(0.0),
        )),
        CssSize::Auto => None,
    }
}

fn parse_corner_radius_token(
    tok: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) -> Option<CssCornerRadius> {
    if let Some(pct) = tok.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()) {
        if pct.is_finite() {
            return Some(CssCornerRadius::Pct(pct.max(0.0)));
        }
        return None;
    }
    parse_len(tok, em, rem, vw, vh).map(|px| CssCornerRadius::Px(px.max(0.0)))
}

fn inherited_changed(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    old.color != new.color
        || old.color_scheme != new.color_scheme
        || (old.font_size - new.font_size).abs() > 1e-4
        || old.font_weight != new.font_weight
        || old.font_bold != new.font_bold
        || old.font_italic != new.font_italic
        || old.font_mono != new.font_mono
        || old.font_family != new.font_family
        || (old.line_height - new.line_height).abs() > 1e-4
        || old.text_align != new.text_align
        || old.text_deco != new.text_deco
        || old.white_space != new.white_space
        || old.visibility != new.visibility
        || old.cursor != new.cursor
        || old.svg_fill() != new.svg_fill()
        || old.svg_stroke() != new.svg_stroke()
        || old.list_style_none != new.list_style_none
        || old.border_collapse != new.border_collapse
        || (old.border_spacing_x - new.border_spacing_x).abs() > 1e-4
        || (old.border_spacing_y - new.border_spacing_y).abs() > 1e-4
        || !css_vars_eq(&old.vars, &new.vars)
}

fn layout_affecting_changed(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    let radii_changed = (0..4).any(|i| !old.border_radii[i].approx_eq(new.border_radii[i]));
    let rare_layout_changed = match (old.rare.as_deref(), new.rare.as_deref()) {
        (None, None) => false,
        (Some(o), Some(n)) => {
            o.content != n.content
                || o.width_calc != n.width_calc
                || o.max_width_calc != n.max_width_calc
                || o.min_width_calc != n.min_width_calc
                || o.height_calc != n.height_calc
                || o.max_height_calc != n.max_height_calc
                || o.min_height_calc != n.min_height_calc
                || o.flex_basis_calc != n.flex_basis_calc
                || o.grid_template_cols != n.grid_template_cols
                || o.grid_template_rows != n.grid_template_rows
                || o.grid_col_line_names != n.grid_col_line_names
                || o.grid_row_line_names != n.grid_row_line_names
                || o.grid_template_areas != n.grid_template_areas
                || o.grid_auto_rows != n.grid_auto_rows
                || o.grid_col != n.grid_col
                || o.grid_row != n.grid_row
                || o.top_calc != n.top_calc
                || o.right_calc != n.right_calc
                || o.bottom_calc != n.bottom_calc
                || o.left_calc != n.left_calc
                || o.transform != n.transform
                || o.filters.is_empty() != n.filters.is_empty()
                || o.container_name != n.container_name
        }
        _ => {
            old.content() != new.content()
                || old.width_calc() != new.width_calc()
                || old.max_width_calc() != new.max_width_calc()
                || old.min_width_calc() != new.min_width_calc()
                || old.height_calc() != new.height_calc()
                || old.max_height_calc() != new.max_height_calc()
                || old.min_height_calc() != new.min_height_calc()
                || old.flex_basis_calc() != new.flex_basis_calc()
                || old.grid_template_cols() != new.grid_template_cols()
                || old.grid_template_rows() != new.grid_template_rows()
                || old.grid_col_line_names() != new.grid_col_line_names()
                || old.grid_row_line_names() != new.grid_row_line_names()
                || old.grid_template_areas() != new.grid_template_areas()
                || old.grid_auto_rows() != new.grid_auto_rows()
                || old.grid_col().unwrap_or(&GridPlacement { start: GridLine::Auto, end: GridLine::Auto })
                    != new.grid_col().unwrap_or(&GridPlacement { start: GridLine::Auto, end: GridLine::Auto })
                || old.grid_row().unwrap_or(&GridPlacement { start: GridLine::Auto, end: GridLine::Auto })
                    != new.grid_row().unwrap_or(&GridPlacement { start: GridLine::Auto, end: GridLine::Auto })
                || old.top_calc() != new.top_calc()
                || old.right_calc() != new.right_calc()
                || old.bottom_calc() != new.bottom_calc()
                || old.left_calc() != new.left_calc()
                || old.transform() != new.transform()
                || old.filters().is_empty() != new.filters().is_empty()
                || old.container_name() != new.container_name()
        }
    };
    old.display != new.display
        || (old.font_size - new.font_size).abs() > 1e-4
        || old.font_weight != new.font_weight
        || old.font_bold != new.font_bold
        || old.font_italic != new.font_italic
        || old.font_mono != new.font_mono
        || old.font_family != new.font_family
        || (old.line_height - new.line_height).abs() > 1e-4
        || old.text_align != new.text_align
        || old.white_space != new.white_space
        || old.list_style_none != new.list_style_none
        || old.margin != new.margin
        || old.margin_auto_x != new.margin_auto_x
        || old.margin_auto_left != new.margin_auto_left
        || old.margin_auto_right != new.margin_auto_right
        || old.padding != new.padding
        || old.padding_pct != new.padding_pct
        || old.border_width != new.border_width
        || radii_changed
        || old.object_fit != new.object_fit
        || old.text_overflow_ellipsis != new.text_overflow_ellipsis
        || old.aspect_ratio != new.aspect_ratio
        || old.width != new.width
        || old.max_width != new.max_width
        || old.min_width != new.min_width
        || old.height != new.height
        || old.max_height != new.max_height
        || old.min_height != new.min_height
        || old.box_sizing_border != new.box_sizing_border
        || old.flex_dir != new.flex_dir
        || old.flex_wrap != new.flex_wrap
        || (old.flex_grow - new.flex_grow).abs() > 1e-4
        || (old.flex_shrink - new.flex_shrink).abs() > 1e-4
        || old.flex_basis != new.flex_basis
        || old.order != new.order
        || old.justify != new.justify
        || old.align != new.align
        || old.justify_items != new.justify_items
        || old.justify_self != new.justify_self
        || old.align_self != new.align_self
        || (old.row_gap - new.row_gap).abs() > 1e-4
        || (old.col_gap - new.col_gap).abs() > 1e-4
        || old.position != new.position
        || old.top != new.top
        || old.right != new.right
        || old.bottom != new.bottom
        || old.left != new.left
        || old.z_index != new.z_index
        || old.float != new.float
        || old.clear != new.clear
        || old.overflow_x != new.overflow_x
        || old.overflow_y != new.overflow_y
        || old.transform_origin != new.transform_origin
        || old.line_clamp != new.line_clamp
        || old.line_clamp_standard != new.line_clamp_standard
        || old.webkit_box != new.webkit_box
        || old.webkit_box_vertical != new.webkit_box_vertical
        || old.border_collapse != new.border_collapse
        || (old.border_spacing_x - new.border_spacing_x).abs() > 1e-4
        || (old.border_spacing_y - new.border_spacing_y).abs() > 1e-4
        || old.container_type != new.container_type
        || old.uses_container_units != new.uses_container_units
        || rare_layout_changed
}

fn style_paint_changed(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    let rare_paint_changed = match (old.rare.as_deref(), new.rare.as_deref()) {
        (None, None) => false,
        (Some(o), Some(n)) => {
            o.background_image != n.background_image
                || o.mask_image != n.mask_image
                || o.background_size != n.background_size
                || o.bg_pos_x != n.bg_pos_x
                || o.bg_pos_y != n.bg_pos_y
                || o.box_shadows != n.box_shadows
                || o.filters != n.filters
                || o.svg_fill != n.svg_fill
                || o.svg_stroke != n.svg_stroke
        }
        _ => {
            old.background_image() != new.background_image()
                || old.mask_image() != new.mask_image()
                || old.background_size() != new.background_size()
                || old.bg_pos_x() != new.bg_pos_x()
                || old.bg_pos_y() != new.bg_pos_y()
                || old.box_shadows() != new.box_shadows()
                || old.filters() != new.filters()
                || old.svg_fill() != new.svg_fill()
                || old.svg_stroke() != new.svg_stroke()
        }
    };
    old.color != new.color
        || old.color_scheme != new.color_scheme
        || old.background != new.background
        || old.has_mask_image != new.has_mask_image
        || old.background_repeat != new.background_repeat
        || old.border_color != new.border_color
        || old.border_colors != new.border_colors
        || old.visibility != new.visibility
        || old.text_deco != new.text_deco
        || old.cursor != new.cursor
        || (old.opacity - new.opacity).abs() > 1e-4
        || old.placeholder_color != new.placeholder_color
        || (old.placeholder_opacity - new.placeholder_opacity).abs() > 1e-4
        || old.placeholder_visibility != new.placeholder_visibility
        || rare_paint_changed
}

#[allow(dead_code)]
fn collect_matching_descendants(
    doc: &Document,
    root_id: NodeId,
    desc: &InvalidationDescendants,
    out: &mut Vec<NodeId>,
) {
    let mut stack = Vec::new();
    if let Some(node) = doc.nodes.get(root_id.0) {
        if let Some(sr) = node.shadow_root {
            stack.push(sr);
        }
        for &c in node.children.iter().rev() {
            stack.push(c);
        }
    }
    while let Some(nid) = stack.pop() {
        let Some(node) = doc.nodes.get(nid.0) else {
            continue;
        };
        let is_inert = match &node.kind {
            NodeKind::Element(e) => {
                let id_hit = !desc.ids.is_empty()
                    && e.id().is_some_and(|eid| desc.ids.contains(eid));
                let cls_hit = !id_hit
                    && !desc.classes.is_empty()
                    && e.get_attr("class").is_some_and(|ca| {
                        ca.split_whitespace()
                            .any(|tok| desc.classes.contains(tok))
                    });
                let tag_hit = !id_hit
                    && !cls_hit
                    && !desc.tags.is_empty()
                    && desc.tags.contains(&e.tag);
                if id_hit || cls_hit || tag_hit {
                    out.push(nid);
                }
                is_non_rendered_tag(&e.tag)
            }
            _ => false,
        };
        if !is_inert {
            if let Some(sr) = node.shadow_root {
                stack.push(sr);
            }
            for &c in node.children.iter().rev() {
                stack.push(c);
            }
        }
    }
}

#[allow(dead_code)]
fn following_siblings(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let Some(p) = doc.nodes.get(id.0).and_then(|n| n.parent) else {
        return Vec::new();
    };
    let kids = &doc.nodes[p.0].children;
    let Some(pos) = kids.iter().position(|&c| c == id) else {
        return Vec::new();
    };
    kids[pos + 1..].to_vec()
}

#[allow(dead_code)]
fn preceding_siblings(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let Some(p) = doc.nodes.get(id.0).and_then(|n| n.parent) else {
        return Vec::new();
    };
    let kids = &doc.nodes[p.0].children;
    let Some(pos) = kids.iter().position(|&c| c == id) else {
        return Vec::new();
    };
    kids[..pos].to_vec()
}

#[allow(dead_code)]
fn expand_invalidation_set(doc: &mut Document, id: NodeId, inval: &InvalidationSet) {
    if id.0 >= doc.nodes.len() || inval.is_noop() {
        return;
    }
    if inval.affects_self {
        doc.mark_style_dirty(id);
    }
    if inval.whole_subtree {
        doc.mark_subtree_style_dirty(id);
    } else if let Some(ref desc) = inval.descendants {
        if !desc.classes.is_empty() || !desc.ids.is_empty() || !desc.tags.is_empty() {
            let mut to_mark = Vec::new();
            collect_matching_descendants(doc, id, desc, &mut to_mark);
            for d in to_mark {
                doc.mark_style_dirty(d);
            }
        }
    }
    if inval.affects_siblings {
        for sib in following_siblings(doc, id) {
            if inval.sibling_descendants {
                doc.mark_subtree_style_dirty(sib);
            } else {
                doc.mark_style_dirty(sib);
            }
        }
    }
    if inval.affects_ancestors {
        let mut ancestors = Vec::new();
        let mut cur = parent_or_shadow_host(doc, id);
        let mut steps = 0usize;
        while let Some(anc) = cur {
            if steps >= doc.nodes.len() {
                break;
            }
            steps += 1;
            ancestors.push(anc);
            cur = parent_or_shadow_host(doc, anc);
        }
        for anc in ancestors {
            if inval.whole_subtree {
                doc.mark_subtree_style_dirty(anc);
            } else {
                doc.mark_style_dirty(anc);
            }
        }
        if inval.affects_siblings {
            for prev in preceding_siblings(doc, id) {
                doc.mark_style_dirty(prev);
            }
        }
    }
}

#[allow(dead_code)]
fn collect_ancestor_chain(doc: &Document, start: Option<NodeId>) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut cur = start;
    let mut steps = 0usize;
    while let Some(nid) = cur {
        if steps >= doc.nodes.len() {
            break;
        }
        steps += 1;
        chain.push(nid);
        cur = parent_or_shadow_host(doc, nid);
    }
    chain
}

#[allow(dead_code)]
fn expand_state_chain_diff(
    doc: &mut Document,
    prev: Option<NodeId>,
    next: Option<NodeId>,
    inval: &InvalidationSet,
) {
    if prev == next || inval.is_noop() {
        return;
    }
    let prev_chain = collect_ancestor_chain(doc, prev);
    let next_chain = collect_ancestor_chain(doc, next);
    let prev_set: HashSet<NodeId> = prev_chain.iter().copied().collect();
    let next_set: HashSet<NodeId> = next_chain.iter().copied().collect();
    for nid in prev_chain {
        if !next_set.contains(&nid) {
            expand_invalidation_set(doc, nid, inval);
        }
    }
    for nid in next_chain {
        if !prev_set.contains(&nid) {
            expand_invalidation_set(doc, nid, inval);
        }
    }
}

#[allow(dead_code)]
fn expand_pending_invals(
    doc: &mut Document,
    index: &CompiledStyleIndex,
    prev_state: MatchState,
    new_state: MatchState,
) {
    let invals = std::mem::take(&mut doc.pending_style_invals);
    for inval in invals {
        match inval {
            StyleInval::Class(id, cls) => {
                if let Some(iset) = index.class_invalidations.get(&cls) {
                    expand_invalidation_set(doc, id, iset);
                }
                if let Some(aset) = index.attr_invalidations.get("class") {
                    expand_invalidation_set(doc, id, aset);
                }
                if let Some(sr) = doc.nodes.get(id.0).and_then(|n| n.shadow_root) {
                    doc.mark_subtree_style_dirty(sr);
                }
            }
            StyleInval::Id(id, id_val) => {
                if let Some(iset) = index.id_invalidations.get(&id_val) {
                    expand_invalidation_set(doc, id, iset);
                }
                if let Some(aset) = index.attr_invalidations.get("id") {
                    expand_invalidation_set(doc, id, aset);
                }
                if let Some(sr) = doc.nodes.get(id.0).and_then(|n| n.shadow_root) {
                    doc.mark_subtree_style_dirty(sr);
                }
            }
            StyleInval::Attr(id, attr) => {
                if let Some(aset) = index.attr_invalidations.get(&attr) {
                    expand_invalidation_set(doc, id, aset);
                }
                if let Some(sr) = doc.nodes.get(id.0).and_then(|n| n.shadow_root) {
                    doc.mark_style_dirty(id);
                    doc.mark_subtree_style_dirty(sr);
                }
            }
            StyleInval::SelfOnly(id) => {
                doc.mark_style_dirty(id);
            }
            StyleInval::Tree(parent) => {
                doc.mark_subtree_style_dirty(parent);
                if index.has_has_selectors {
                    let mut ancestors = Vec::new();
                    let mut cur = parent_or_shadow_host(doc, parent);
                    let mut steps = 0usize;
                    while let Some(anc) = cur {
                        if steps >= doc.nodes.len() {
                            break;
                        }
                        steps += 1;
                        ancestors.push(anc);
                        cur = parent_or_shadow_host(doc, anc);
                    }
                    for anc in ancestors {
                        doc.mark_style_dirty(anc);
                    }
                }
            }
            StyleInval::FullRestyle => {
                doc.mark_subtree_style_dirty(doc.root);
            }
        }
    }

    expand_state_chain_diff(doc, prev_state.hovered, new_state.hovered, &index.state_invalidations[0]);
    if prev_state.focused != new_state.focused && !index.state_invalidations[1].is_noop() {
        if let Some(pf) = prev_state.focused {
            expand_invalidation_set(doc, pf, &index.state_invalidations[1]);
        }
        if let Some(nf) = new_state.focused {
            expand_invalidation_set(doc, nf, &index.state_invalidations[1]);
        }
        if index.has_focus_within {
            expand_state_chain_diff(
                doc,
                prev_state.focused,
                new_state.focused,
                &index.state_invalidations[1],
            );
        }
    }
    expand_state_chain_diff(doc, prev_state.active, new_state.active, &index.state_invalidations[2]);
}

#[allow(dead_code)]
fn query_needs_block_size(cond: &str) -> bool {
    cond.contains("height") || cond.contains("aspect-ratio") || cond.contains("orientation")
}

#[allow(dead_code)]
fn container_name_matches(cname: Option<&str>, req: &str) -> bool {
    cname.is_some_and(|names| names.split_ascii_whitespace().any(|n| n == req))
}

#[allow(dead_code)]
fn match_container_query(
    active_containers: &[(Option<&str>, ContainerType, f32, f32)],
    req_name: Option<&str>,
    cond: &str,
    dark: bool,
) -> Option<(f32, f32)> {
    let needs_block = query_needs_block_size(cond);
    for &(cname, ctype, cw, ch) in active_containers.iter().rev() {
        if ctype == ContainerType::Normal {
            continue;
        }
        if let Some(req) = req_name {
            if !container_name_matches(cname, req) {
                continue;
            }
            if needs_block && ctype != ContainerType::Size {
                return None;
            }
            return media_matches(cond, dark, cw, ch).then_some((cw, ch));
        }
        if needs_block && ctype != ContainerType::Size {
            continue;
        }
        return media_matches(cond, dark, cw, ch).then_some((cw, ch));
    }
    None
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn eval_container_rules_for_node(
    doc: &Document,
    id: NodeId,
    parent_style: &ComputedStyle,
    index: &CompiledStyleIndex,
    active_containers: &[(Option<&str>, ContainerType, f32, f32)],
    dark: bool,
    root_fs: f32,
    vw: f32,
    vh: f32,
    state: &MatchState,
    anc_bloom: u64,
) -> Option<ComputedStyle> {
    if active_containers.is_empty() {
        return None;
    }
    let NodeKind::Element(ref e) = doc.nodes.get(id.0)?.kind else {
        return None;
    };
    let mut seen_classes: Vec<&str> = Vec::new();
    let mut matched: Vec<MatchedDecl> = Vec::new();
    let mut matched_cq_dims: Option<(f32, f32)> = None;
    if !index.container_rules.is_empty() {
        index.container_rules.collect_matches_where(
            &index.sheets,
            doc,
            id,
            e,
            state,
            anc_bloom,
            None,
            DeclSource::Main,
            &mut seen_classes,
            &mut matched,
            |rule| {
                let Some((ref req_name, ref cq_cond)) = rule.container_query else {
                    return false;
                };
                if let Some(dims) =
                    match_container_query(active_containers, req_name.as_deref(), cq_cond, dark)
                {
                    matched_cq_dims = Some(dims);
                    true
                } else {
                    false
                }
            },
        );
    }
    let has_container_rule_match = !matched.is_empty();
    let inline_attr = e.get_attr("style");
    if !has_container_rule_match {
        let parent_has_cq_var = parent_style.vars.has_cq_unit();
        let inline_may_use_cq = inline_attr.is_some_and(|s| {
            str_contains_cq_unit(s)
                || (parent_has_cq_var && contains_ascii_ci(s.as_bytes(), b"var("))
        });
        if !inline_may_use_cq {
            if !index.has_any_cq_unit_rules && !parent_has_cq_var {
                return None;
            }
            let normal_may_use_cq = index.normal.has_matching_rule_where(
                &index.sheets,
                doc,
                id,
                e,
                state,
                anc_bloom,
                &mut seen_classes,
                |ir| ir.uses_cq_units || (parent_has_cq_var && ir.has_var_ref),
            );
            if !normal_may_use_cq {
                return None;
            }
        }
    }

    let eff_cw = active_containers
        .iter()
        .rev()
        .find(|&&(_, ct, _, _)| ct != ContainerType::Normal)
        .map(|&(_, _, cw, _)| cw)
        .or_else(|| matched_cq_dims.map(|(cw, _)| cw))
        .unwrap_or(vw);
    let eff_ch = active_containers
        .iter()
        .rev()
        .find(|&&(_, ct, _, ch)| {
            ct == ContainerType::Size || (ct == ContainerType::InlineSize && ch > 0.0)
        })
        .map(|&(_, _, _, ch)| ch)
        .or_else(|| matched_cq_dims.filter(|&(_, ch)| ch > 0.0).map(|(_, ch)| ch))
        .unwrap_or(vh);

    index.normal.collect_matches(
        &index.sheets,
        doc,
        id,
        e,
        state,
        anc_bloom,
        None,
        DeclSource::Main,
        &mut seen_classes,
        &mut matched,
    );
    matched.sort_by_key(|m| (m.key, m.order));
    let inline_decls = inline_attr.map(parse_decls).unwrap_or_default();

    let mut st = ComputedStyle::inherit_from(parent_style);

    let mut ua_normal: Vec<&Decl> = Vec::new();
    let mut after_pres: Vec<&Decl> = Vec::new();
    for &m in &matched {
        if m.key.0 == 0 {
            ua_normal.push(resolve_matched_decl(m, index, None, None, None));
        }
    }
    for &m in &matched {
        if matches!(m.key.0, 1..=3) {
            after_pres.push(resolve_matched_decl(m, index, None, None, None));
        }
    }
    for d in inline_decls.iter().filter(|d| !d.important) {
        after_pres.push(d);
    }
    for &m in &matched {
        if m.key.0 == 4 {
            after_pres.push(resolve_matched_decl(m, index, None, None, None));
        }
    }
    for d in inline_decls.iter().filter(|d| d.important) {
        after_pres.push(d);
    }
    for &m in &matched {
        if matches!(m.key.0, 5..=7) {
            after_pres.push(resolve_matched_decl(m, index, None, None, None));
        }
    }

    for d in ua_normal.iter().chain(after_pres.iter()) {
        if d.prop.starts_with("--") {
            insert_custom_var(&mut st.vars, &parent_style.vars, &d.prop, &d.val);
        }
    }

    let _cq_guard = ActiveCqGuard::enter(eff_cw, eff_ch);
    apply_decl_batch(&mut st, &ua_normal, parent_style, dark, root_fs, vw, vh, eff_cw, eff_ch);
    apply_presentational_attrs(doc, id, &mut st);
    apply_decl_batch(&mut st, &after_pres, parent_style, dark, root_fs, vw, vh, eff_cw, eff_ch);
    apply_placeholder_style(
        doc,
        id,
        e,
        index,
        state,
        anc_bloom,
        dark,
        root_fs,
        vw,
        vh,
        eff_cw,
        eff_ch,
        &mut st,
    );
    propagate_html_canvas_bg(doc, e, doc.nodes[id.0].parent, parent_style, &mut st);
    if is_non_rendered_tag(&e.tag) {
        st.display = Display::None;
    }
    if !has_container_rule_match && !st.uses_container_units {
        return None;
    }
    Some(st)
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn compute_styles_incremental(
    doc: &mut Document,
    index: &CompiledStyleIndex,
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
    prev_state: MatchState,
    styles: &mut Vec<Rc<ComputedStyle>>,
) -> IncrementalRestyleStats {
    let match_state = MatchState {
        hovered,
        focused,
        active,
    };
    let state_affected = compute_state_affected(doc, &match_state);

    if doc.full_restyle_needed || styles.len() != doc.nodes.len() {
        styles.clear();
        let def_rc = Rc::new(ComputedStyle::default());
        styles.resize_with(doc.nodes.len(), || Rc::clone(&def_rc));
        let mut stats = IncrementalRestyleStats {
            full_restyle: true,
            ..IncrementalRestyleStats::default()
        };
        let mut layout_dirty = Vec::new();
        let mut paint_dirty = Vec::new();
        compute_subtree_with_index(
            doc,
            doc.root,
            index,
            dark,
            vw,
            vh,
            match_state,
            &state_affected,
            16.0,
            0,
            0,
            false,
            None,
            false,
            false,
            styles,
            Some(&mut stats),
            &mut layout_dirty,
            &mut paint_dirty,
        );
        doc.mark_layout_dirty(doc.root);
        stats.layout_dirty_nodes = 1;
        doc.clear_style_dirty_all();
        return stats;
    }

    expand_pending_invals(doc, index, prev_state, match_state);

    let mut stats = IncrementalRestyleStats::default();
    let root_dirty = doc.nodes.get(doc.root.0).map_or(0, |n| n.dirty);
    if (root_dirty & (DIRTY_STYLE | DIRTY_SUBTREE_STYLE | DIRTY_CHILD_STYLE)) == 0 {
        doc.clear_style_dirty_all();
        return stats;
    }

    let mut layout_dirty = Vec::new();
    let mut paint_dirty = Vec::new();
    compute_subtree_with_index(
        doc,
        doc.root,
        index,
        dark,
        vw,
        vh,
        match_state,
        &state_affected,
        16.0,
        0,
        0,
        false,
        None,
        true,
        false,
        styles,
        Some(&mut stats),
        &mut layout_dirty,
        &mut paint_dirty,
    );
    for id in layout_dirty {
        doc.mark_layout_dirty(id);
    }
    for id in paint_dirty {
        doc.mark_paint_dirty(id);
    }
    doc.clear_style_dirty_all();
    stats
}

pub fn compute_styles(
    doc: &Document,
    sheets: &[CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
) -> Vec<Rc<ComputedStyle>> {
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
) -> Vec<Rc<ComputedStyle>> {
    let refs: Vec<&CssSheet> = sheets.iter().collect();
    compute_styles_refs(doc, &refs, dark, vw, vh, hovered, focused, active)
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_refs(
    doc: &Document,
    sheets: &[&CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
) -> Vec<Rc<ComputedStyle>> {
    let index = CompiledStyleIndex::build_from_refs(sheets, dark, vw, vh);
    compute_styles_with_index(doc, &index, dark, vw, vh, hovered, focused, active)
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_with_index(
    doc: &Document,
    index: &CompiledStyleIndex,
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
) -> Vec<Rc<ComputedStyle>> {
    let def_rc = Rc::new(ComputedStyle::default());
    let mut styles = vec![def_rc; doc.nodes.len()];
    let match_state = MatchState {
        hovered,
        focused,
        active,
    };
    let state_affected = compute_state_affected(doc, &match_state);
    let mut layout_dirty = Vec::new();
    let mut paint_dirty = Vec::new();
    compute_subtree_with_index(
        doc,
        doc.root,
        index,
        dark,
        vw,
        vh,
        match_state,
        &state_affected,
        16.0,
        0,
        0,
        false,
        None,
        false,
        false,
        &mut styles,
        None,
        &mut layout_dirty,
        &mut paint_dirty,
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
    base_styles: &[Rc<ComputedStyle>],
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
    base_styles: &[Rc<ComputedStyle>],
) -> PseudoStyles {
    let refs: Vec<&CssSheet> = sheets.iter().collect();
    compute_pseudo_styles_refs(doc, &refs, dark, vw, vh, hovered, focused, active, base_styles)
}

#[allow(clippy::too_many_arguments)]
pub fn compute_pseudo_styles_refs(
    doc: &Document,
    sheets: &[&CssSheet],
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
    base_styles: &[Rc<ComputedStyle>],
) -> PseudoStyles {
    let index = CompiledStyleIndex::build_from_refs(sheets, dark, vw, vh);
    compute_pseudo_styles_with_index(
        doc,
        &index,
        dark,
        vw,
        vh,
        hovered,
        focused,
        active,
        base_styles,
    )
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn compute_pseudo_styles_with_index(
    doc: &Document,
    index: &CompiledStyleIndex,
    dark: bool,
    vw: f32,
    vh: f32,
    hovered: Option<NodeId>,
    focused: Option<NodeId>,
    active: Option<NodeId>,
    base_styles: &[Rc<ComputedStyle>],
) -> PseudoStyles {
    let mut out = PseudoStyles::default();
    let has_shadow_roots = doc.nodes.iter().any(|n| n.shadow_root.is_some());
    if index.before.is_empty() && index.after.is_empty() && !has_shadow_roots {
        return out;
    }
    let root_fs = doc
        .document_element()
        .and_then(|id| base_styles.get(id.0))
        .map_or(16.0, |st| st.font_size);
    let match_state = MatchState {
        hovered,
        focused,
        active,
    };
    let mut shadow_cache: HashMap<NodeId, Rc<CompiledStyleIndex>> = HashMap::new();
    compute_pseudo_subtree_with_index(
        doc,
        doc.root,
        index,
        dark,
        root_fs,
        vw,
        vh,
        &match_state,
        0,
        0,
        base_styles,
        &mut shadow_cache,
        &mut out,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn compute_pseudo_subtree_with_index(
    doc: &Document,
    start_id: NodeId,
    index: &CompiledStyleIndex,
    dark: bool,
    root_fs: f32,
    vw: f32,
    vh: f32,
    match_state: &MatchState,
    shadow_depth: usize,
    init_anc_bloom: u64,
    base_styles: &[Rc<ComputedStyle>],
    shadow_cache: &mut HashMap<NodeId, Rc<CompiledStyleIndex>>,
    out: &mut PseudoStyles,
) {
    let has_pseudos = !index.before.is_empty() || !index.after.is_empty();
    let mut seen_classes: Vec<&str> = Vec::new();
    let mut matched: Vec<MatchedDecl> = Vec::new();
    let mut work: Vec<(NodeId, u64)> = vec![(start_id, init_anc_bloom)];
    while let Some((id, anc_bloom)) = work.pop() {
        let Some(node) = doc.nodes.get(id.0) else {
            continue;
        };
        let mut next_bloom = anc_bloom;
        let own_shadow_rc: Option<Rc<CompiledStyleIndex>> = if shadow_depth < 16 {
            node.shadow_root.map(|sr| {
                shadow_cache
                    .entry(sr)
                    .or_insert_with(|| build_shadow_index(doc, sr, dark, vw, vh))
                    .clone()
            })
        } else {
            None
        };
        if let NodeKind::Element(e) = &node.kind {
            if is_non_rendered_tag(&e.tag) {
                continue;
            }
            next_bloom |= e.elem_bloom;
            let Some(parent_style) = base_styles.get(id.0) else {
                continue;
            };
            if parent_style.display == Display::None {
                continue;
            }
            let own_has_pseudos = own_shadow_rc
                .as_deref()
                .is_some_and(|sh| !sh.before.is_empty() || !sh.after.is_empty());
            let mut slot_chain: Vec<(NodeId, Rc<CompiledStyleIndex>)> = Vec::new();
            let mut slot_cur = doc.assigned_slot(id);
            let mut sdepth = 0usize;
            while let Some(slot_id) = slot_cur {
                if sdepth >= 16 {
                    break;
                }
                sdepth += 1;
                if let Some((slot_sr, _)) = doc.owning_shadow_root(slot_id) {
                    let sh_rc = shadow_cache
                        .entry(slot_sr)
                        .or_insert_with(|| build_shadow_index(doc, slot_sr, dark, vw, vh))
                        .clone();
                    if !sh_rc.slotted_rules.is_empty() {
                        slot_chain.push((slot_id, sh_rc));
                    }
                }
                slot_cur = doc.assigned_slot(slot_id);
            }
            if has_pseudos || own_has_pseudos || !slot_chain.is_empty() {
                for (kind, kind_name, ridx, own_ridx) in [
                    (
                        PseudoEl::Before,
                        "before",
                        &index.before,
                        own_shadow_rc.as_deref().map(|sh| &sh.before),
                    ),
                    (
                        PseudoEl::After,
                        "after",
                        &index.after,
                        own_shadow_rc.as_deref().map(|sh| &sh.after),
                    ),
                ] {
                    matched.clear();
                    if !ridx.is_empty() {
                        ridx.collect_matches(
                            &index.sheets,
                            doc,
                            id,
                            e,
                            match_state,
                            anc_bloom,
                            None,
                            DeclSource::Main,
                            &mut seen_classes,
                            &mut matched,
                        );
                    }
                    if let (Some(own_sh), Some(oridx)) = (own_shadow_rc.as_deref(), own_ridx) {
                        if !oridx.is_empty() {
                            let mut host_tmp: Vec<MatchedDecl> = Vec::new();
                            oridx.collect_matches(
                                &own_sh.sheets,
                                doc,
                                id,
                                e,
                                match_state,
                                anc_bloom,
                                Some(2),
                                DeclSource::OwnShadow,
                                &mut seen_classes,
                                &mut host_tmp,
                            );
                            for m in host_tmp {
                                let csel = &own_sh.sheets[m.sheet_idx as usize].rules
                                    [m.rule_idx as usize]
                                    .1
                                    .compiled[m.sel_idx as usize];
                                if sel_targets_host(&csel.sel) {
                                    matched.push(m);
                                }
                            }
                        }
                    }
                    let mut slotted_sh_ref: Option<&CompiledStyleIndex> = None;
                    if slot_chain.len() == 1 {
                        let (slot_id, ref sh_rc) = slot_chain[0];
                        let sh_unlayered = sh_rc.normal.unlayered;
                        for ir in &sh_rc.slotted_rules {
                            let rule = &sh_rc.sheets[ir.sheet_idx as usize].rules
                                [ir.rule_idx as usize]
                                .1;
                            let csel = &rule.compiled[ir.sel_idx as usize];
                            if csel.sel.sub_pseudo_el.as_deref() == Some(kind_name)
                                && !csel.slotted_arg.is_empty()
                                && doc.matches_compiled(slot_id, &csel.sel, match_state)
                                && csel
                                    .slotted_arg
                                    .iter()
                                    .any(|arg_sel| doc.matches_compiled(id, arg_sel, match_state))
                            {
                                push_matched_decls(
                                    rule,
                                    ir,
                                    2,
                                    sh_unlayered,
                                    DeclSource::ParentShadow,
                                    &mut matched,
                                );
                                slotted_sh_ref = Some(sh_rc.as_ref());
                            }
                        }
                    } else if !slot_chain.is_empty() {
                        // Match against any forwarded slot along the chain.
                        let mut fwd_matched: Vec<(MatchedDecl, &Decl)> = Vec::new();
                        for (slot_id, ref sh_rc) in &slot_chain {
                            let sh_unlayered = sh_rc.normal.unlayered;
                            let mut tmp = Vec::new();
                            for ir in &sh_rc.slotted_rules {
                                let rule = &sh_rc.sheets[ir.sheet_idx as usize].rules
                                    [ir.rule_idx as usize]
                                    .1;
                                let csel = &rule.compiled[ir.sel_idx as usize];
                                if csel.sel.sub_pseudo_el.as_deref() == Some(kind_name)
                                    && !csel.slotted_arg.is_empty()
                                    && doc.matches_compiled(*slot_id, &csel.sel, match_state)
                                    && csel.slotted_arg.iter().any(|arg_sel| {
                                        doc.matches_compiled(id, arg_sel, match_state)
                                    })
                                {
                                    push_matched_decls(
                                        rule,
                                        ir,
                                        2,
                                        sh_unlayered,
                                        DeclSource::ParentShadow,
                                        &mut tmp,
                                    );
                                }
                            }
                            for m in tmp {
                                let d = &sh_rc.sheets[m.sheet_idx as usize].rules
                                    [m.rule_idx as usize]
                                    .1
                                    .decls[m.decl_idx as usize];
                                fwd_matched.push((m, d));
                            }
                        }
                        if !fwd_matched.is_empty() {
                            let own_sh_ref = own_shadow_rc.as_deref();
                            let mut all: Vec<(MatchedDecl, &Decl)> = matched
                                .iter()
                                .copied()
                                .map(|m| {
                                    (m, resolve_matched_decl(m, index, own_sh_ref, None, None))
                                })
                                .collect();
                            all.extend(fwd_matched);
                            all.sort_by_key(|(m, _)| (m.key, m.order));
                            let mut st = ComputedStyle::inherit_from(parent_style);
                            let ordered: Vec<&Decl> = all.iter().map(|(_, d)| *d).collect();
                            for d in &ordered {
                                if d.prop.starts_with("--") {
                                    insert_custom_var(&mut st.vars, &parent_style.vars, &d.prop, &d.val);
                                }
                            }
                            apply_decl_batch(&mut st, &ordered, parent_style, dark, root_fs, vw, vh, vw, vh);
                            if st.content().is_some() && st.display != Display::None {
                                match kind {
                                    PseudoEl::Before => {
                                        out.before.insert(id, Rc::new(st));
                                    }
                                    PseudoEl::After => {
                                        out.after.insert(id, Rc::new(st));
                                    }
                                    PseudoEl::Placeholder
                                    | PseudoEl::Slotted
                                    | PseudoEl::Part
                                    | PseudoEl::Other => {}
                                }
                            }
                            continue;
                        }
                    }
                    if matched.is_empty() {
                        continue;
                    }
                    matched.sort_by_key(|m| (m.key, m.order));
                    let own_sh_ref = own_shadow_rc.as_deref();
                    let mut st = ComputedStyle::inherit_from(parent_style);
                    let ordered: Vec<&Decl> = matched
                        .iter()
                        .map(|&m| resolve_matched_decl(m, index, own_sh_ref, slotted_sh_ref, None))
                        .collect();
                    for d in &ordered {
                        if d.prop.starts_with("--") {
                            insert_custom_var(&mut st.vars, &parent_style.vars, &d.prop, &d.val);
                        }
                    }
                    apply_decl_batch(&mut st, &ordered, parent_style, dark, root_fs, vw, vh, vw, vh);
                    if st.content().is_some() && st.display != Display::None {
                        match kind {
                            PseudoEl::Before => {
                                out.before.insert(id, Rc::new(st));
                            }
                            PseudoEl::After => {
                                out.after.insert(id, Rc::new(st));
                            }
                            PseudoEl::Placeholder
                            | PseudoEl::Slotted
                            | PseudoEl::Part
                            | PseudoEl::Other => {}
                        }
                    }
                }
            }
        }
        if shadow_depth < 16 {
            if let (Some(sr), Some(sh_rc)) = (node.shadow_root, own_shadow_rc) {
                for &child in &doc.nodes[sr.0].children {
                    compute_pseudo_subtree_with_index(
                        doc,
                        child,
                        &sh_rc,
                        dark,
                        root_fs,
                        vw,
                        vh,
                        match_state,
                        shadow_depth + 1,
                        0,
                        base_styles,
                        shadow_cache,
                        out,
                    );
                }
            }
        }
        for &child in node.children.iter().rev() {
            work.push((child, next_bloom));
        }
    }
}

#[inline]
fn is_non_rendered_tag(tag: &str) -> bool {
    matches!(tag, "head" | "script" | "style" | "template" | "noscript")
}

fn build_shadow_index(doc: &Document, sr: NodeId, dark: bool, vw: f32, vh: f32) -> Rc<CompiledStyleIndex> {
    let shadow_sheets: Vec<Rc<CssSheet>> = doc
        .shadow_styles(sr)
        .into_iter()
        .map(|s| Rc::new(parse_css(&s)))
        .collect();
    Rc::new(CompiledStyleIndex::build(&shadow_sheets, dark, vw, vh))
}

#[allow(clippy::too_many_arguments)]
fn compute_subtree_with_index(
    doc: &Document,
    start_id: NodeId,
    index: &CompiledStyleIndex,
    dark: bool,
    vw: f32,
    vh: f32,
    match_state: MatchState,
    state_affected: &HashSet<NodeId>,
    init_root_fs: f32,
    shadow_depth: usize,
    init_anc_bloom: u64,
    init_has_container_anc: bool,
    part_ctx: Option<(&CompiledStyleIndex, NodeId, u64)>,
    incremental: bool,
    init_force_subtree: bool,
    styles: &mut [Rc<ComputedStyle>],
    mut stats: Option<&mut IncrementalRestyleStats>,
    layout_dirty: &mut Vec<NodeId>,
    paint_dirty: &mut Vec<NodeId>,
) {
    let default_root_parent = ComputedStyle {
        display: Display::Block,
        background: Color::WHITE,
        ..ComputedStyle::default()
    };
    let mut work: Vec<(NodeId, f32, u64, bool, bool)> = vec![(
        start_id,
        init_root_fs,
        init_anc_bloom,
        init_has_container_anc,
        init_force_subtree,
    )];
    let mut matched: Vec<MatchedDecl> = Vec::new();
    let mut seen_classes: Vec<&str> = Vec::new();
    let mut sibling_caches: HashMap<NodeId, Vec<(NodeId, u64)>> = HashMap::new();
    let mut host_shadow_indices: HashMap<NodeId, Rc<CompiledStyleIndex>> = HashMap::new();

    while let Some((id, root_fs, anc_bloom, has_container_anc, force_subtree)) = work.pop() {
        let dirty = doc.nodes[id.0].dirty;
        let need_self =
            !incremental || force_subtree || (dirty & (DIRTY_STYLE | DIRTY_SUBTREE_STYLE)) != 0;
        let mut next_force_subtree =
            !incremental || force_subtree || (dirty & DIRTY_SUBTREE_STYLE) != 0;
        let has_dirty_desc = (dirty & DIRTY_CHILD_STYLE) != 0;

        if !need_self && !next_force_subtree && !has_dirty_desc {
            continue;
        }

        let (is_html, prune_children) = match &doc.nodes[id.0].kind {
            NodeKind::Element(e) => (e.tag == "html", is_non_rendered_tag(&e.tag)),
            _ => (false, false),
        };

        let mut own_shadow_rc: Option<Rc<CompiledStyleIndex>> = None;

        if need_self {
            if shadow_depth < 16 {
                if let Some(sr) = doc.nodes[id.0].shadow_root {
                    own_shadow_rc = Some(build_shadow_index(doc, sr, dark, vw, vh));
                }
            }
            let parent_id = doc.nodes[id.0].parent;
            let parent_shadow_rc: Option<Rc<CompiledStyleIndex>> =
                parent_id.and_then(|p| host_shadow_indices.get(&p).cloned());

            let mut shared_hit: Option<Rc<ComputedStyle>> = None;
            let mut share_key: Option<(NodeId, u64)> = None;

            if let NodeKind::Element(ref e) = doc.nodes[id.0].kind {
                if let Some(p) = parent_id {
                    if id != doc.root
                        && doc.nodes[id.0].shadow_root.is_none()
                        && parent_shadow_rc.is_none()
                        && e.id().is_none()
                        && e.get_attr("style").is_none()
                        && !state_affected.contains(&id)
                        && doc.nodes[p.0].children.len() > 1
                    {
                        let tag_low: Cow<'_, str> =
                            if e.tag.bytes().any(|b| b.is_ascii_uppercase()) {
                                Cow::Owned(e.tag.to_ascii_lowercase())
                            } else {
                                Cow::Borrowed(e.tag.as_str())
                            };
                        if !is_sibling_share_excluded_tag(tag_low.as_ref())
                            && !is_non_rendered_tag(tag_low.as_ref())
                        {
                            let bflags = index.bucket_flags_for(tag_low.as_ref(), e);
                            if (bflags
                                & (SEL_FLAG_SIBLING
                                    | SEL_FLAG_POSITIONAL
                                    | SEL_FLAG_HAS
                                    | SEL_FLAG_HOST))
                                == 0
                            {
                                let h = hash_sibling_attrs(tag_low.as_ref(), e);
                                let check_empty = (bflags & SEL_FLAG_EMPTY) != 0;
                                if let Some(entries) = sibling_caches.get(&p) {
                                    for &(cand_id, cand_h) in entries {
                                        if cand_h == h && cand_id != id {
                                            if let NodeKind::Element(ref cand_e) =
                                                doc.nodes[cand_id.0].kind
                                            {
                                                if e.tag.eq_ignore_ascii_case(&cand_e.tag)
                                                    && e.ns == cand_e.ns
                                                    && e.attrs == cand_e.attrs
                                                    && (!check_empty
                                                        || is_dom_empty(doc, id)
                                                            == is_dom_empty(doc, cand_id))
                                                {
                                                    shared_hit = Some(Rc::clone(&styles[cand_id.0]));
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                                if shared_hit.is_none() {
                                    share_key = Some((p, h));
                                }
                            }
                        }
                    }
                }
            }

            let mut st: Rc<ComputedStyle> = if let Some(shared) = shared_hit {
                if let Some(ref mut st_out) = stats {
                    st_out.shared_siblings += 1;
                }
                shared
            } else {
                let parent_style: &ComputedStyle = parent_id
                    .map(|p| {
                        if let Some(slot_id) = doc.assigned_slot(id) {
                            styles[slot_id.0].as_ref()
                        } else {
                            styles[p.0].as_ref()
                        }
                    })
                    .unwrap_or(&default_root_parent);
                let mut st = ComputedStyle::inherit_from(parent_style);

                if shadow_depth == 0 && id == doc.root {
                    for (prop, init_val) in &index.property_initials {
                        if init_val.len() <= MAX_CSS_VAR_LEN {
                            st.vars.insert(prop.clone(), init_val.clone());
                        }
                    }
                }

                if let NodeKind::Element(ref e) = doc.nodes[id.0].kind {
                    matched.clear();
                    let main_author_origin = if part_ctx.is_some() { Some(2u8) } else { None };
                    index.normal.collect_matches(
                        &index.sheets,
                        doc,
                        id,
                        e,
                        &match_state,
                        anc_bloom,
                        main_author_origin,
                        DeclSource::Main,
                        &mut seen_classes,
                        &mut matched,
                    );

                    if !index.container_rules.is_empty() && !has_container_anc {
                        index.container_rules.collect_matches_where(
                            &index.sheets,
                            doc,
                            id,
                            e,
                            &match_state,
                            anc_bloom,
                            main_author_origin,
                            DeclSource::Main,
                            &mut seen_classes,
                            &mut matched,
                            |rule| {
                                rule.container_query
                                    .as_ref()
                                    .is_some_and(|(_, cond)| media_matches(cond, dark, vw, vh))
                            },
                        );
                    }

                    let inner_shadow_origin = if part_ctx.is_some() { 3u8 } else { 2u8 };
                    if let Some(ref own_sh) = own_shadow_rc {
                        if !own_sh.host_rules.is_empty() {
                            let sh_unlayered = own_sh.normal.unlayered;
                            for ir in &own_sh.host_rules {
                                if (ir.ancestor_bloom & anc_bloom) != ir.ancestor_bloom {
                                    continue;
                                }
                                let rule =
                                    &own_sh.sheets[ir.sheet_idx as usize].rules[ir.rule_idx as usize].1;
                                let csel = &rule.compiled[ir.sel_idx as usize];
                                if doc.matches_compiled(id, &csel.sel, &match_state) {
                                    push_matched_decls(
                                        rule,
                                        ir,
                                        inner_shadow_origin,
                                        sh_unlayered,
                                        DeclSource::OwnShadow,
                                        &mut matched,
                                    );
                                }
                            }
                        }
                    }

                    let mut fwd_slotted_decls: Vec<(MatchedDecl, Rc<CompiledStyleIndex>)> =
                        Vec::new();
                    if let Some(ref par_sh) = parent_shadow_rc {
                        if let Some(slot_id) = doc.assigned_slot(id) {
                            if !par_sh.slotted_rules.is_empty() {
                                let sh_unlayered = par_sh.normal.unlayered;
                                for ir in &par_sh.slotted_rules {
                                    let rule = &par_sh.sheets[ir.sheet_idx as usize].rules
                                        [ir.rule_idx as usize]
                                        .1;
                                    let csel = &rule.compiled[ir.sel_idx as usize];
                                    if csel.sel.sub_pseudo_el.is_none()
                                        && !csel.slotted_arg.is_empty()
                                        && doc.matches_compiled(slot_id, &csel.sel, &match_state)
                                        && csel.slotted_arg.iter().any(|arg_sel| {
                                            doc.matches_compiled(id, arg_sel, &match_state)
                                        })
                                    {
                                        push_matched_decls(
                                            rule,
                                            ir,
                                            inner_shadow_origin,
                                            sh_unlayered,
                                            DeclSource::ParentShadow,
                                            &mut matched,
                                        );
                                    }
                                }
                            }
                            let mut fwd_cur = doc.assigned_slot(slot_id);
                            let mut fwd_depth = 0usize;
                            while let Some(fwd_slot) = fwd_cur {
                                if fwd_depth >= 16 {
                                    break;
                                }
                                fwd_depth += 1;
                                if let Some((fwd_sr, fwd_host)) = doc.owning_shadow_root(fwd_slot) {
                                    let fwd_sh = host_shadow_indices
                                        .entry(fwd_host)
                                        .or_insert_with(|| build_shadow_index(doc, fwd_sr, dark, vw, vh))
                                        .clone();
                                    if !fwd_sh.slotted_rules.is_empty() {
                                        let sh_unlayered = fwd_sh.normal.unlayered;
                                        let mut tmp = Vec::new();
                                        for ir in &fwd_sh.slotted_rules {
                                            let rule = &fwd_sh.sheets[ir.sheet_idx as usize].rules
                                                [ir.rule_idx as usize]
                                                .1;
                                            let csel = &rule.compiled[ir.sel_idx as usize];
                                            if csel.sel.sub_pseudo_el.is_none()
                                                && !csel.slotted_arg.is_empty()
                                                && doc.matches_compiled(fwd_slot, &csel.sel, &match_state)
                                                && csel.slotted_arg.iter().any(|arg_sel| {
                                                    doc.matches_compiled(id, arg_sel, &match_state)
                                                })
                                            {
                                                push_matched_decls(
                                                    rule,
                                                    ir,
                                                    inner_shadow_origin,
                                                    sh_unlayered,
                                                    DeclSource::ParentShadow,
                                                    &mut tmp,
                                                );
                                            }
                                        }
                                        for m in tmp {
                                            fwd_slotted_decls.push((m, Rc::clone(&fwd_sh)));
                                        }
                                    }
                                }
                                fwd_cur = doc.assigned_slot(fwd_slot);
                            }
                        }
                    }

                    if let Some((outer_idx, host_id, host_anc_bloom)) = part_ctx {
                        if !outer_idx.part_rules.is_empty() && e.get_attr("part").is_some() {
                            let out_unlayered = outer_idx.normal.unlayered;
                            for ir in &outer_idx.part_rules {
                                if (ir.ancestor_bloom & host_anc_bloom) != ir.ancestor_bloom {
                                    continue;
                                }
                                let rule = &outer_idx.sheets[ir.sheet_idx as usize].rules
                                    [ir.rule_idx as usize]
                                    .1;
                                let csel = &rule.compiled[ir.sel_idx as usize];
                                if let Some(ref part_arg) = csel.sel.pseudo_arg {
                                    if doc.matches_part(id, part_arg)
                                        && doc.matches_compiled(host_id, &csel.sel, &match_state)
                                    {
                                        push_matched_decls(
                                            rule,
                                            ir,
                                            1,
                                            out_unlayered,
                                            DeclSource::OuterPart,
                                            &mut matched,
                                        );
                                    }
                                }
                            }
                        }
                    }

                    matched.sort_by_key(|m| (m.key, m.order));
                    let inline_decls = e.get_attr("style").map(parse_decls).unwrap_or_default();
                    let own_sh_ref = own_shadow_rc.as_deref();
                    let par_sh_ref = parent_shadow_rc.as_deref();
                    let out_part_ref = part_ctx.map(|(oi, _, _)| oi);

                    let mut ua_normal: Vec<&Decl> = Vec::new();
                    let mut after_pres: Vec<&Decl> = Vec::new();
                    for &m in &matched {
                        if m.key.0 == 0 {
                            ua_normal.push(resolve_matched_decl(
                                m,
                                index,
                                own_sh_ref,
                                par_sh_ref,
                                out_part_ref,
                            ));
                        }
                    }
                    if fwd_slotted_decls.is_empty() {
                        for &m in &matched {
                            if matches!(m.key.0, 1..=3) {
                                after_pres.push(resolve_matched_decl(
                                    m,
                                    index,
                                    own_sh_ref,
                                    par_sh_ref,
                                    out_part_ref,
                                ));
                            }
                        }
                        for d in inline_decls.iter().filter(|d| !d.important) {
                            after_pres.push(d);
                        }
                        for &m in &matched {
                            if m.key.0 == 4 {
                                after_pres.push(resolve_matched_decl(
                                    m,
                                    index,
                                    own_sh_ref,
                                    par_sh_ref,
                                    out_part_ref,
                                ));
                            }
                        }
                        for d in inline_decls.iter().filter(|d| d.important) {
                            after_pres.push(d);
                        }
                        for &m in &matched {
                            if matches!(m.key.0, 5..=7) {
                                after_pres.push(resolve_matched_decl(
                                    m,
                                    index,
                                    own_sh_ref,
                                    par_sh_ref,
                                    out_part_ref,
                                ));
                            }
                        }
                    } else {
                        for &m in &matched {
                            if matches!(m.key.0, 1..=3) {
                                after_pres.push(resolve_matched_decl(
                                    m,
                                    index,
                                    own_sh_ref,
                                    par_sh_ref,
                                    out_part_ref,
                                ));
                            }
                        }
                        for (m, fwd_sh) in &fwd_slotted_decls {
                            if matches!(m.key.0, 1..=3) {
                                after_pres.push(
                                    &fwd_sh.sheets[m.sheet_idx as usize].rules
                                        [m.rule_idx as usize]
                                        .1
                                        .decls[m.decl_idx as usize],
                                );
                            }
                        }
                        for d in inline_decls.iter().filter(|d| !d.important) {
                            after_pres.push(d);
                        }
                        for &m in &matched {
                            if m.key.0 == 4 {
                                after_pres.push(resolve_matched_decl(
                                    m,
                                    index,
                                    own_sh_ref,
                                    par_sh_ref,
                                    out_part_ref,
                                ));
                            }
                        }
                        for (m, fwd_sh) in &fwd_slotted_decls {
                            if m.key.0 == 4 {
                                after_pres.push(
                                    &fwd_sh.sheets[m.sheet_idx as usize].rules
                                        [m.rule_idx as usize]
                                        .1
                                        .decls[m.decl_idx as usize],
                                );
                            }
                        }
                        for d in inline_decls.iter().filter(|d| d.important) {
                            after_pres.push(d);
                        }
                        for &m in &matched {
                            if matches!(m.key.0, 5..=7) {
                                after_pres.push(resolve_matched_decl(
                                    m,
                                    index,
                                    own_sh_ref,
                                    par_sh_ref,
                                    out_part_ref,
                                ));
                            }
                        }
                        for (m, fwd_sh) in &fwd_slotted_decls {
                            if matches!(m.key.0, 5..=7) {
                                after_pres.push(
                                    &fwd_sh.sheets[m.sheet_idx as usize].rules
                                        [m.rule_idx as usize]
                                        .1
                                        .decls[m.decl_idx as usize],
                                );
                            }
                        }
                    }

                    for d in ua_normal.iter().chain(after_pres.iter()) {
                        if d.prop.starts_with("--") {
                            insert_custom_var(&mut st.vars, &parent_style.vars, &d.prop, &d.val);
                        }
                    }

                    apply_decl_batch(&mut st, &ua_normal, parent_style, dark, root_fs, vw, vh, vw, vh);
                    apply_presentational_attrs(doc, id, &mut st);
                    apply_decl_batch(&mut st, &after_pres, parent_style, dark, root_fs, vw, vh, vw, vh);
                    apply_placeholder_style(
                        doc,
                        id,
                        e,
                        index,
                        &match_state,
                        anc_bloom,
                        dark,
                        root_fs,
                        vw,
                        vh,
                        vw,
                        vh,
                        &mut st,
                    );
                    propagate_html_canvas_bg(doc, e, parent_id, parent_style, &mut st);
                }
                Rc::new(st)
            };

            if prune_children {
                Rc::make_mut(&mut st).display = Display::None;
            }
            if let Some(ref mut st_out) = stats {
                st_out.restyled_nodes += 1;
            }
            if incremental {
                let old = &styles[id.0];
                if layout_affecting_changed(old, &st) {
                    layout_dirty.push(id);
                    if let Some(ref mut st_out) = stats {
                        st_out.layout_dirty_nodes += 1;
                    }
                } else if style_paint_changed(old, &st) {
                    paint_dirty.push(id);
                }
                if inherited_changed(old, &st)
                    || (is_html
                        && (old.background != st.background
                            || old.background_image() != st.background_image()
                            || old.background_size() != st.background_size()
                            || old.background_repeat != st.background_repeat
                            || old.bg_pos_x() != st.bg_pos_x()
                            || old.bg_pos_y() != st.bg_pos_y()))
                {
                    next_force_subtree = true;
                }
            }
            styles[id.0] = st;

            if let Some((p, h)) = share_key {
                let entries = sibling_caches.entry(p).or_default();
                if entries.len() < 12 {
                    entries.push((id, h));
                }
            }
        }

        if prune_children {
            continue;
        }

        let next_root_fs = if is_html {
            styles[id.0].font_size
        } else {
            root_fs
        };
        let next_anc_bloom = match &doc.nodes[id.0].kind {
            NodeKind::Element(e) => anc_bloom | e.elem_bloom,
            _ => anc_bloom,
        };
        let next_has_container =
            has_container_anc || styles[id.0].container_type != ContainerType::Normal;

        if shadow_depth < 16 {
            if let Some(sr) = doc.nodes[id.0].shadow_root {
                let sr_dirty = doc.nodes[sr.0].dirty;
                let need_shadow = !incremental
                    || next_force_subtree
                    || (sr_dirty & (DIRTY_STYLE | DIRTY_SUBTREE_STYLE | DIRTY_CHILD_STYLE)) != 0;
                let any_light_child_needs_work = !incremental
                    || next_force_subtree
                    || doc.nodes[id.0].children.iter().any(|&c| {
                        (doc.nodes[c.0].dirty
                            & (DIRTY_STYLE | DIRTY_SUBTREE_STYLE | DIRTY_CHILD_STYLE))
                            != 0
                    });
                if need_shadow || any_light_child_needs_work {
                    let sh_rc = own_shadow_rc
                        .take()
                        .unwrap_or_else(|| build_shadow_index(doc, sr, dark, vw, vh));
                    if need_shadow {
                        if !incremental
                            || next_force_subtree
                            || (sr_dirty & (DIRTY_STYLE | DIRTY_SUBTREE_STYLE)) != 0
                        {
                            let mut sr_st = ComputedStyle::inherit_from(&styles[id.0]);
                            for (prop, init_val) in &sh_rc.property_initials {
                                if init_val.len() <= MAX_CSS_VAR_LEN {
                                    sr_st.vars.insert(prop.clone(), init_val.clone());
                                }
                            }
                            styles[sr.0] = Rc::new(sr_st);
                        }
                        let shadow_force =
                            next_force_subtree || (sr_dirty & DIRTY_SUBTREE_STYLE) != 0;
                        for &child in &doc.nodes[sr.0].children {
                            compute_subtree_with_index(
                                doc,
                                child,
                                &sh_rc,
                                dark,
                                vw,
                                vh,
                                match_state,
                                state_affected,
                                next_root_fs,
                                shadow_depth + 1,
                                0,
                                next_has_container,
                                Some((index, id, anc_bloom)),
                                incremental,
                                shadow_force,
                                styles,
                                stats.as_deref_mut(),
                                layout_dirty,
                                paint_dirty,
                            );
                        }
                    }
                    if any_light_child_needs_work && !sh_rc.slotted_rules.is_empty() {
                        host_shadow_indices.insert(id, sh_rc);
                    }
                }
            }
        }

        for &child in doc.nodes[id.0].children.iter().rev() {
            if !incremental
                || next_force_subtree
                || (doc.nodes[child.0].dirty
                    & (DIRTY_STYLE | DIRTY_SUBTREE_STYLE | DIRTY_CHILD_STYLE))
                    != 0
            {
                work.push((
                    child,
                    next_root_fs,
                    next_anc_bloom,
                    next_has_container,
                    next_force_subtree,
                ));
            }
        }
    }
}

fn propagate_html_canvas_bg(
    doc: &Document,
    e: &ElemData,
    parent_id: Option<NodeId>,
    parent_style: &ComputedStyle,
    st: &mut ComputedStyle,
) {
    if !e.tag.eq_ignore_ascii_case("body") {
        return;
    }
    if st.background.is_visible() || !matches!(st.background_image(), BackgroundImage::None) {
        return;
    }
    let parent_is_html = parent_id
        .and_then(|pid| doc.elem(pid))
        .is_some_and(|pe| pe.tag.eq_ignore_ascii_case("html"));
    if !parent_is_html {
        return;
    }
    if parent_style.background.is_visible()
        || !matches!(parent_style.background_image(), BackgroundImage::None)
    {
        st.background = parent_style.background;
        st.background_repeat = parent_style.background_repeat;
        if let Some(pr) = parent_style.rare.as_deref() {
            let r = st.rare_mut();
            r.background_image = pr.background_image.clone();
            r.background_size = pr.background_size;
            r.bg_pos_x = pr.bg_pos_x;
            r.bg_pos_y = pr.bg_pos_y;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_placeholder_style(
    doc: &Document,
    id: NodeId,
    e: &ElemData,
    index: &CompiledStyleIndex,
    match_state: &MatchState,
    anc_bloom: u64,
    dark: bool,
    root_fs: f32,
    vw: f32,
    vh: f32,
    cw: f32,
    ch: f32,
    st: &mut ComputedStyle,
) {
    if !matches!(e.tag.as_str(), "input" | "textarea") || index.placeholder.is_empty() {
        return;
    }
    let mut seen_classes: Vec<&str> = Vec::new();
    let mut ph_matched: Vec<MatchedDecl> = Vec::new();
    index.placeholder.collect_matches(
        &index.sheets,
        doc,
        id,
        e,
        match_state,
        anc_bloom,
        None,
        DeclSource::Main,
        &mut seen_classes,
        &mut ph_matched,
    );
    if ph_matched.is_empty() {
        return;
    }
    ph_matched.sort_by_key(|m| (m.key, m.order));
    let default_ph_color = Color { r: 130, g: 130, b: 140, a: 255 };
    let mut ph_st = ComputedStyle::inherit_from(st);
    ph_st.color = default_ph_color;
    ph_st.opacity = 1.0;
    ph_st.visibility = Visibility::Visible;
    let mut ph_decls: Vec<&Decl> = Vec::with_capacity(ph_matched.len());
    for &m in &ph_matched {
        let d = &index.sheets[m.sheet_idx as usize].rules[m.rule_idx as usize].1.decls
            [m.decl_idx as usize];
        if d.prop.starts_with("--") {
            insert_custom_var(&mut ph_st.vars, &st.vars, &d.prop, &d.val);
        }
        ph_decls.push(d);
    }
    apply_decl_batch(&mut ph_st, &ph_decls, st, dark, root_fs, vw, vh, cw, ch);
    if ph_st.color != default_ph_color || ph_decls.iter().any(|d| d.prop == "color") {
        st.placeholder_color = Some(ph_st.color);
    }
    st.placeholder_opacity = ph_st.opacity.clamp(0.0, 1.0);
    st.placeholder_visibility = ph_st.visibility;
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
    if matches!(e.tag.as_str(), "table" | "td" | "th")
        && st.width == SizeVal::Auto
        && st.width_calc().is_none()
    {
        if let Some(raw_w) = e.get_attr("width").map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(pct) = raw_w
                .strip_suffix('%')
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                st.width = SizeVal::Pct(pct);
            } else {
                let num = strip_suffix_ascii_ci(raw_w, "px").unwrap_or(raw_w).trim();
                if let Some(px) = num.parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0) {
                    st.width = SizeVal::Px(px);
                }
            }
        }
    }
    if e.tag == "table" {
        if let Some(cs) = e.get_attr("cellspacing").and_then(|v| {
            let t = v.trim();
            let num = strip_suffix_ascii_ci(t, "px").unwrap_or(t).trim();
            num.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0)
        }) {
            st.border_spacing_x = cs;
            st.border_spacing_y = cs;
        }
    }
    if matches!(e.tag.as_str(), "td" | "th") {
        let mut cur = doc.nodes[id.0].parent;
        while let Some(anc) = cur {
            if let Some(ae) = doc.elem(anc) {
                if ae.tag == "table" {
                    if let Some(cp) = ae.get_attr("cellpadding").and_then(|v| {
                        let t = v.trim();
                        let num = strip_suffix_ascii_ci(t, "px").unwrap_or(t).trim();
                        num.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0)
                    }) {
                        st.padding = Edges { top: cp, right: cp, bottom: cp, left: cp };
                        st.padding_pct = Edges::default();
                    }
                    break;
                }
            }
            cur = doc.nodes[anc.0].parent;
        }
    }
}

fn var_refs_name(val: &str, name: &str, depth: usize) -> bool {
    let mut paren_closes: Option<Vec<u32>> = None;
    var_refs_name_inner(val, 0, val.len(), name, depth, &mut paren_closes)
}

fn var_refs_name_inner(
    root: &str,
    start: usize,
    end_bound: usize,
    name: &str,
    depth: usize,
    paren_closes: &mut Option<Vec<u32>>,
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
    vars: &mut CssVars,
    parent_vars: &CssVars,
    prop: &str,
    val: &str,
) {
    let trimmed = val.trim();
    if trimmed.eq_ignore_ascii_case("initial") {
        vars.remove(prop);
        return;
    }
    if trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("unset") {
        if let Some(pv) = parent_vars.get(prop) {
            vars.insert(prop.to_string(), pv.clone());
        } else {
            vars.remove(prop);
        }
        return;
    }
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
    vars: &'a CssVars,
    rem_bytes: usize,
    rem_steps: usize,
    rem_scan_bytes: usize,
    root_parens: Option<Vec<u32>>,
    var_parens: HashMap<&'a str, Vec<u32>>,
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
            Some(k) => self.var_parens.get(k).map(Vec::as_slice),
            None => self.root_parens.as_deref(),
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

fn resolve_vars(val: &str, vars: &CssVars, depth: u8) -> Option<String> {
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
                let found_var = ctx
                    .vars
                    .get_key_value(name.trim())
                    .map(|(k, v)| (k.as_str(), v.trim()));
                let mut replaced = match found_var {
                    Some((_, "")) => Some(String::new()),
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
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i = next_after_escape(s, i);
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
            b',' if parens == 0 && brackets == 0 => return (&s[..i], Some(&s[i + 1..])),
            _ => {}
        }
        i += 1;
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
    eval_media_expr(low, dark, vw, vh, 0).unwrap_or(false)
}

fn eval_media_expr(expr: &str, dark: bool, vw: f32, vh: f32, depth: usize) -> Option<bool> {
    if depth >= MAX_CSS_DEPTH {
        return None;
    }
    let s = expr.trim();
    if s.is_empty() {
        return Some(true);
    }
    let s = strip_prefix_ascii_ci(s, "only")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map(str::trim)
        .unwrap_or(s);

    if let Some(rest) = strip_leading_not(s) {
        return eval_media_expr(rest, dark, vw, vh, depth + 1).map(|b| !b);
    }

    let or_parts = split_top_level_keyword(s, "or");
    if or_parts.len() > 1 {
        let mut any_unknown = false;
        for part in or_parts {
            match eval_media_expr(part, dark, vw, vh, depth + 1) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => any_unknown = true,
            }
        }
        return if any_unknown { None } else { Some(false) };
    }

    let and_parts = split_top_level_keyword(s, "and");
    if and_parts.len() > 1 {
        let mut any_unknown = false;
        for part in and_parts {
            match eval_media_expr(part, dark, vw, vh, depth + 1) {
                Some(false) => return Some(false),
                Some(true) => {}
                None => any_unknown = true,
            }
        }
        return if any_unknown { None } else { Some(true) };
    }

    if let Some(inner) = strip_outer_parens(s) {
        if split_top_level_keyword(inner, "or").len() > 1
            || split_top_level_keyword(inner, "and").len() > 1
            || strip_leading_not(inner).is_some()
            || strip_outer_parens(inner).is_some()
        {
            return eval_media_expr(inner, dark, vw, vh, depth + 1);
        }
        return eval_media_feature(inner, dark, vw, vh);
    }

    match s {
        "all" | "screen" => Some(true),
        "print" | "speech" | "aural" | "braille" | "embossed" | "handheld" | "projection"
        | "tty" | "tv" => Some(false),
        _ => None,
    }
}

fn parse_media_len(raw: &str) -> Option<f32> {
    let t = raw.trim();
    if t == "0" {
        return Some(0.0);
    }
    let px = if let Some(n) = t.strip_suffix("px") {
        n.trim().parse::<f32>().ok()
    } else if let Some(n) = t.strip_suffix("rem").or_else(|| t.strip_suffix("em")) {
        n.trim().parse::<f32>().ok().map(|v| v * 16.0)
    } else if let Some(n) = t.strip_suffix("pt") {
        n.trim().parse::<f32>().ok().map(|v| v * 96.0 / 72.0)
    } else if let Some(n) = t.strip_suffix("cm") {
        n.trim().parse::<f32>().ok().map(|v| v * 96.0 / 2.54)
    } else if let Some(n) = t.strip_suffix("mm") {
        n.trim().parse::<f32>().ok().map(|v| v * 96.0 / 25.4)
    } else if let Some(n) = t.strip_suffix("in") {
        n.trim().parse::<f32>().ok().map(|v| v * 96.0)
    } else {
        None
    };
    px.filter(|v| v.is_finite())
}

fn parse_media_resolution_dppx(raw: &str) -> Option<f32> {
    let t = raw.trim();
    let dppx = if let Some(n) = t.strip_suffix("dppx") {
        n.trim().parse::<f32>().ok()
    } else if let Some(n) = t.strip_suffix("dpi") {
        n.trim().parse::<f32>().ok().map(|v| v / 96.0)
    } else if let Some(n) = t.strip_suffix("dpcm") {
        n.trim().parse::<f32>().ok().map(|v| v * 2.54 / 96.0)
    } else if let Some(n) = t.strip_suffix('x') {
        n.trim().parse::<f32>().ok()
    } else {
        t.parse::<f32>().ok()
    };
    dppx.filter(|v| v.is_finite() && *v >= 0.0)
}

#[derive(Clone, Copy)]
enum MediaRangeFeature {
    Width,
    Height,
    AspectRatio,
    Color,
    Resolution,
}

fn parse_media_range_feature(name: &str) -> Option<MediaRangeFeature> {
    match name.trim() {
        "width" | "device-width" => Some(MediaRangeFeature::Width),
        "height" | "device-height" => Some(MediaRangeFeature::Height),
        "aspect-ratio" | "device-aspect-ratio" => Some(MediaRangeFeature::AspectRatio),
        "color" => Some(MediaRangeFeature::Color),
        "resolution" => Some(MediaRangeFeature::Resolution),
        _ => None,
    }
}

fn media_range_current_val(feat: MediaRangeFeature, vw: f32, vh: f32) -> f32 {
    match feat {
        MediaRangeFeature::Width => vw,
        MediaRangeFeature::Height => vh,
        MediaRangeFeature::AspectRatio => vw / vh.max(1.0),
        MediaRangeFeature::Color => 8.0,
        MediaRangeFeature::Resolution => 1.0,
    }
}

fn parse_media_range_val(feat: MediaRangeFeature, raw: &str) -> Option<f32> {
    match feat {
        MediaRangeFeature::Width | MediaRangeFeature::Height => parse_media_len(raw),
        MediaRangeFeature::AspectRatio => parse_aspect_ratio(raw.trim()),
        MediaRangeFeature::Color => raw.trim().parse::<f32>().ok().filter(|v| v.is_finite()),
        MediaRangeFeature::Resolution => parse_media_resolution_dppx(raw),
    }
}

fn eval_media_cmp(a: f32, op: &str, b: f32) -> bool {
    match op {
        "<" => a < b,
        "<=" => a <= b,
        ">" => a > b,
        ">=" => a >= b,
        "=" => (a - b).abs() < 0.01,
        _ => false,
    }
}

fn eval_media_range(inner: &str, vw: f32, vh: f32) -> Option<bool> {
    let b = inner.as_bytes();
    let mut terms: Vec<&str> = Vec::new();
    let mut ops: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        let op_len = if i + 1 < b.len()
            && matches!((b[i], b[i + 1]), (b'<', b'=') | (b'>', b'='))
        {
            2
        } else if matches!(b[i], b'<' | b'>' | b'=') {
            1
        } else {
            0
        };
        if op_len > 0 {
            terms.push(inner[start..i].trim());
            ops.push(&inner[i..i + op_len]);
            i += op_len;
            start = i;
        } else {
            i += 1;
        }
    }
    terms.push(inner[start..].trim());
    match (terms.as_slice(), ops.as_slice()) {
        ([t0, t1], [op]) => {
            if let Some(feat) = parse_media_range_feature(t0) {
                let rhs = parse_media_range_val(feat, t1)?;
                let cur = media_range_current_val(feat, vw, vh);
                Some(eval_media_cmp(cur, op, rhs))
            } else if let Some(feat) = parse_media_range_feature(t1) {
                let lhs = parse_media_range_val(feat, t0)?;
                let cur = media_range_current_val(feat, vw, vh);
                Some(eval_media_cmp(lhs, op, cur))
            } else {
                None
            }
        }
        ([t0, t1, t2], [op0, op1]) => {
            let dir_ok = (matches!(*op0, "<" | "<=") && matches!(*op1, "<" | "<="))
                || (matches!(*op0, ">" | ">=") && matches!(*op1, ">" | ">="));
            if !dir_ok {
                return None;
            }
            let feat = parse_media_range_feature(t1)?;
            let lhs = parse_media_range_val(feat, t0)?;
            let rhs = parse_media_range_val(feat, t2)?;
            let cur = media_range_current_val(feat, vw, vh);
            Some(eval_media_cmp(lhs, op0, cur) && eval_media_cmp(cur, op1, rhs))
        }
        _ => None,
    }
}

fn eval_media_feature(inner: &str, dark: bool, vw: f32, vh: f32) -> Option<bool> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((raw_name, raw_val)) = trimmed.split_once(':') {
        let name = raw_name.trim();
        let val = raw_val.trim();
        return match name {
            "prefers-color-scheme" => match val {
                "dark" => Some(dark),
                "light" => Some(!dark),
                _ => None,
            },
            "min-width" | "min-device-width" => parse_media_len(val).map(|px| vw >= px),
            "max-width" | "max-device-width" => parse_media_len(val).map(|px| vw <= px),
            "width" | "device-width" => parse_media_len(val).map(|px| (vw - px).abs() < 0.5),
            "min-height" | "min-device-height" => parse_media_len(val).map(|px| vh >= px),
            "max-height" | "max-device-height" => parse_media_len(val).map(|px| vh <= px),
            "height" | "device-height" => parse_media_len(val).map(|px| (vh - px).abs() < 0.5),
            "orientation" => match val {
                "portrait" => Some(vh >= vw),
                "landscape" => Some(vw > vh),
                _ => None,
            },
            "min-aspect-ratio" | "min-device-aspect-ratio" => {
                parse_aspect_ratio(val).map(|r| vh > 0.0 && (vw / vh) >= r)
            }
            "max-aspect-ratio" | "max-device-aspect-ratio" => {
                parse_aspect_ratio(val).map(|r| vh > 0.0 && (vw / vh) <= r)
            }
            "aspect-ratio" | "device-aspect-ratio" => {
                parse_aspect_ratio(val).map(|r| vh > 0.0 && ((vw / vh) - r).abs() < 0.01)
            }
            "pointer" | "any-pointer" => match val {
                "fine" => Some(true),
                "coarse" | "none" => Some(false),
                _ => None,
            },
            "hover" | "any-hover" => match val {
                "hover" => Some(true),
                "none" => Some(false),
                _ => None,
            },
            "forced-colors" => match val {
                "none" => Some(true),
                "active" => Some(false),
                _ => None,
            },
            "prefers-reduced-motion" => match val {
                "no-preference" => Some(true),
                "reduce" => Some(false),
                _ => None,
            },
            "prefers-contrast" => match val {
                "no-preference" => Some(true),
                "more" | "high" | "less" | "low" | "custom" => Some(false),
                _ => None,
            },
            "prefers-reduced-transparency" => match val {
                "no-preference" => Some(true),
                "reduce" => Some(false),
                _ => None,
            },
            "color" => val.parse::<i32>().ok().map(|n| n == 8),
            "min-color" => val.parse::<i32>().ok().map(|n| 8 >= n),
            "max-color" => val.parse::<i32>().ok().map(|n| 8 <= n),
            "color-gamut" => match val {
                "srgb" => Some(true),
                "p3" | "rec2020" => Some(false),
                _ => None,
            },
            "update" => match val {
                "fast" => Some(true),
                "slow" | "none" => Some(false),
                _ => None,
            },
            "scripting" => match val {
                "enabled" => Some(true),
                "none" | "initial-only" => Some(false),
                _ => None,
            },
            "inverted-colors" => match val {
                "none" => Some(true),
                "inverted" => Some(false),
                _ => None,
            },
            "display-mode" => match val {
                "browser" => Some(true),
                "fullscreen" | "standalone" | "minimal-ui" | "window-controls-overlay" => {
                    Some(false)
                }
                _ => None,
            },
            "overflow-block" => match val {
                "scroll" => Some(true),
                "none" | "paged" => Some(false),
                _ => None,
            },
            "overflow-inline" => match val {
                "scroll" => Some(true),
                "none" => Some(false),
                _ => None,
            },
            "min-resolution" | "-webkit-min-device-pixel-ratio" => {
                parse_media_resolution_dppx(val).map(|r| 1.0 >= r)
            }
            "max-resolution" | "-webkit-max-device-pixel-ratio" => {
                parse_media_resolution_dppx(val).map(|r| 1.0 <= r)
            }
            "resolution" => parse_media_resolution_dppx(val).map(|r| (1.0 - r).abs() < 0.01),
            _ => None,
        };
    }
    if trimmed.contains('<') || trimmed.contains('>') || trimmed.contains('=') {
        return eval_media_range(trimmed, vw, vh);
    }
    match trimmed {
        "color" | "hover" | "any-hover" | "pointer" | "any-pointer" | "scripting" | "update"
        | "color-gamut" | "overflow-block" | "overflow-inline" => Some(true),
        "monochrome" | "grid" | "forced-colors" | "prefers-reduced-motion"
        | "prefers-contrast" | "inverted-colors" => Some(false),
        _ => None,
    }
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
            | "color-scheme"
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
            | "list-style"
            | "list-style-type"
            | "visibility"
            | "cursor"
            | "fill"
            | "stroke"
            | "border-collapse"
            | "border-spacing"
    )
}

macro_rules! set_rare_calc {
    ($st:expr, $field:ident, $val:expr) => {
        if let Some(c) = $val {
            $st.rare_mut().$field = Some(c);
        } else if let Some(r) = $st.rare.as_deref_mut() {
            r.$field = None;
        }
    };
}

macro_rules! copy_rare_opt_eq {
    ($st:expr, $src:expr, $field:ident) => {
        if let Some(v) = $src.rare.as_deref().and_then(|r| r.$field.clone()) {
            $st.rare_mut().$field = Some(v);
        } else if let Some(r) = $st.rare.as_deref_mut() {
            r.$field = None;
        }
    };
}

macro_rules! copy_rare_vec {
    ($st:expr, $src:expr, $field:ident) => {
        if let Some(sr) = $src.rare.as_deref() {
            if !sr.$field.is_empty() {
                $st.rare_mut().$field = sr.$field.clone();
            } else if let Some(r) = $st.rare.as_deref_mut() {
                r.$field.clear();
            }
        } else if let Some(r) = $st.rare.as_deref_mut() {
            r.$field.clear();
        }
    };
}

macro_rules! copy_rare_copy {
    ($st:expr, $src:expr, $field:ident, $def:expr) => {
        if let Some(sr) = $src.rare.as_deref() {
            if sr.$field != $def {
                $st.rare_mut().$field = sr.$field;
            } else if let Some(r) = $st.rare.as_deref_mut() {
                r.$field = $def;
            }
        } else if let Some(r) = $st.rare.as_deref_mut() {
            r.$field = $def;
        }
    };
}

fn copy_prop(st: &mut ComputedStyle, prop: &str, src: &ComputedStyle) {
    match prop {
        "display" => {
            st.display = src.display;
            st.webkit_box = src.webkit_box;
        }
        "position" => st.position = src.position,
        "top" | "inset-block-start" => {
            st.top = src.top;
            copy_rare_opt_eq!(st, src, top_calc);
        }
        "right" | "inset-inline-end" => {
            st.right = src.right;
            copy_rare_opt_eq!(st, src, right_calc);
        }
        "bottom" | "inset-block-end" => {
            st.bottom = src.bottom;
            copy_rare_opt_eq!(st, src, bottom_calc);
        }
        "left" | "inset-inline-start" => {
            st.left = src.left;
            copy_rare_opt_eq!(st, src, left_calc);
        }
        "inset-inline" => {
            st.left = src.left;
            st.right = src.right;
            copy_rare_opt_eq!(st, src, left_calc);
            copy_rare_opt_eq!(st, src, right_calc);
        }
        "inset-block" => {
            st.top = src.top;
            st.bottom = src.bottom;
            copy_rare_opt_eq!(st, src, top_calc);
            copy_rare_opt_eq!(st, src, bottom_calc);
        }
        "inset" => {
            st.top = src.top;
            st.right = src.right;
            st.bottom = src.bottom;
            st.left = src.left;
            copy_rare_opt_eq!(st, src, top_calc);
            copy_rare_opt_eq!(st, src, right_calc);
            copy_rare_opt_eq!(st, src, bottom_calc);
            copy_rare_opt_eq!(st, src, left_calc);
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
        "color-scheme" => st.color_scheme = src.color_scheme,
        "mask-image" | "-webkit-mask-image" | "mask" | "-webkit-mask" => {
            st.has_mask_image = src.has_mask_image;
            copy_rare_opt_eq!(st, src, mask_image);
        }
        "background" => {
            st.background = src.background;
            st.background_repeat = src.background_repeat;
            if let Some(sr) = src.rare.as_deref() {
                let r = st.rare_mut();
                r.background_image = sr.background_image.clone();
                r.background_size = sr.background_size;
                r.bg_pos_x = sr.bg_pos_x;
                r.bg_pos_y = sr.bg_pos_y;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.background_image = BackgroundImage::None;
                r.background_size = BgSize::Auto;
                r.bg_pos_x = BgPos::Pct(0.0);
                r.bg_pos_y = BgPos::Pct(0.0);
            }
        }
        "background-color" => st.background = src.background,
        "background-image" => {
            let img = src.background_image();
            if !matches!(img, BackgroundImage::None) {
                st.rare_mut().background_image = img.clone();
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.background_image = BackgroundImage::None;
            }
        }
        "background-size" => copy_rare_copy!(st, src, background_size, BgSize::Auto),
        "background-repeat" => st.background_repeat = src.background_repeat,
        "background-position" => {
            copy_rare_copy!(st, src, bg_pos_x, BgPos::Pct(0.0));
            copy_rare_copy!(st, src, bg_pos_y, BgPos::Pct(0.0));
        }
        "background-position-x" => copy_rare_copy!(st, src, bg_pos_x, BgPos::Pct(0.0)),
        "background-position-y" => copy_rare_copy!(st, src, bg_pos_y, BgPos::Pct(0.0)),
        "fill" => copy_rare_opt_eq!(st, src, svg_fill),
        "stroke" => copy_rare_opt_eq!(st, src, svg_stroke),
        "visibility" => st.visibility = src.visibility,
        "object-fit" => st.object_fit = src.object_fit,
        "text-overflow" => st.text_overflow_ellipsis = src.text_overflow_ellipsis,
        "aspect-ratio" => st.aspect_ratio = src.aspect_ratio,
        "box-shadow" => copy_rare_vec!(st, src, box_shadows),
        "content" => copy_rare_opt_eq!(st, src, content),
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
        "list-style" | "list-style-type" => st.list_style_none = src.list_style_none,
        "margin" => {
            st.margin = src.margin;
            st.margin_auto_x = src.margin_auto_x;
            st.margin_auto_left = src.margin_auto_left;
            st.margin_auto_right = src.margin_auto_right;
        }
        "margin-top" | "margin-block-start" => st.margin.top = src.margin.top,
        "margin-right" | "margin-inline-end" => {
            st.margin.right = src.margin.right;
            st.margin_auto_right = src.margin_auto_right;
            st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
        }
        "margin-bottom" | "margin-block-end" => st.margin.bottom = src.margin.bottom,
        "margin-left" | "margin-inline-start" => {
            st.margin.left = src.margin.left;
            st.margin_auto_left = src.margin_auto_left;
            st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
        }
        "margin-inline" => {
            st.margin.left = src.margin.left;
            st.margin.right = src.margin.right;
            st.margin_auto_left = src.margin_auto_left;
            st.margin_auto_right = src.margin_auto_right;
            st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
        }
        "margin-block" => {
            st.margin.top = src.margin.top;
            st.margin.bottom = src.margin.bottom;
        }
        "padding" => {
            st.padding = src.padding;
            st.padding_pct = src.padding_pct;
        }
        "padding-top" | "padding-block-start" => {
            st.padding.top = src.padding.top;
            st.padding_pct.top = src.padding_pct.top;
        }
        "padding-right" | "padding-inline-end" => {
            st.padding.right = src.padding.right;
            st.padding_pct.right = src.padding_pct.right;
        }
        "padding-bottom" | "padding-block-end" => {
            st.padding.bottom = src.padding.bottom;
            st.padding_pct.bottom = src.padding_pct.bottom;
        }
        "padding-left" | "padding-inline-start" => {
            st.padding.left = src.padding.left;
            st.padding_pct.left = src.padding_pct.left;
        }
        "padding-inline" => {
            st.padding.left = src.padding.left;
            st.padding.right = src.padding.right;
            st.padding_pct.left = src.padding_pct.left;
            st.padding_pct.right = src.padding_pct.right;
        }
        "padding-block" => {
            st.padding.top = src.padding.top;
            st.padding.bottom = src.padding.bottom;
            st.padding_pct.top = src.padding_pct.top;
            st.padding_pct.bottom = src.padding_pct.bottom;
        }
        "box-sizing" => st.box_sizing_border = src.box_sizing_border,
        "border" => {
            st.border_width = src.border_width;
            st.border_color = src.border_color;
            st.border_colors = src.border_colors;
        }
        "border-top" | "border-block-start" => {
            st.border_width.top = src.border_width.top;
            st.border_colors[0] = src.border_colors[0];
        }
        "border-right" | "border-inline-end" => {
            st.border_width.right = src.border_width.right;
            st.border_colors[1] = src.border_colors[1];
        }
        "border-bottom" | "border-block-end" => {
            st.border_width.bottom = src.border_width.bottom;
            st.border_colors[2] = src.border_colors[2];
        }
        "border-left" | "border-inline-start" => {
            st.border_width.left = src.border_width.left;
            st.border_colors[3] = src.border_colors[3];
        }
        "border-inline" => {
            st.border_width.left = src.border_width.left;
            st.border_width.right = src.border_width.right;
            st.border_colors[3] = src.border_colors[3];
            st.border_colors[1] = src.border_colors[1];
        }
        "border-block" => {
            st.border_width.top = src.border_width.top;
            st.border_width.bottom = src.border_width.bottom;
            st.border_colors[0] = src.border_colors[0];
            st.border_colors[2] = src.border_colors[2];
        }
        "border-width" | "border-style" => st.border_width = src.border_width,
        "border-top-width" | "border-block-start-width" | "border-top-style"
        | "border-block-start-style" => st.border_width.top = src.border_width.top,
        "border-right-width" | "border-inline-end-width" | "border-right-style"
        | "border-inline-end-style" => st.border_width.right = src.border_width.right,
        "border-bottom-width" | "border-block-end-width" | "border-bottom-style"
        | "border-block-end-style" => st.border_width.bottom = src.border_width.bottom,
        "border-left-width" | "border-inline-start-width" | "border-left-style"
        | "border-inline-start-style" => st.border_width.left = src.border_width.left,
        "border-inline-width" | "border-inline-style" => {
            st.border_width.left = src.border_width.left;
            st.border_width.right = src.border_width.right;
        }
        "border-block-width" | "border-block-style" => {
            st.border_width.top = src.border_width.top;
            st.border_width.bottom = src.border_width.bottom;
        }
        "border-color" => {
            st.border_color = src.border_color;
            st.border_colors = src.border_colors;
        }
        "border-top-color" | "border-block-start-color" => {
            st.border_colors[0] = src.border_colors[0];
            st.border_color = src.border_colors[0];
        }
        "border-right-color" | "border-inline-end-color" => {
            st.border_colors[1] = src.border_colors[1];
            st.border_color = src.border_colors[1];
        }
        "border-bottom-color" | "border-block-end-color" => {
            st.border_colors[2] = src.border_colors[2];
            st.border_color = src.border_colors[2];
        }
        "border-left-color" | "border-inline-start-color" => {
            st.border_colors[3] = src.border_colors[3];
            st.border_color = src.border_colors[3];
        }
        "border-inline-color" => {
            st.border_colors[3] = src.border_colors[3];
            st.border_colors[1] = src.border_colors[1];
            st.border_color = src.border_colors[3];
        }
        "border-block-color" => {
            st.border_colors[0] = src.border_colors[0];
            st.border_colors[2] = src.border_colors[2];
            st.border_color = src.border_colors[0];
        }
        "border-radius" => {
            st.border_radii = src.border_radii;
        }
        "border-top-left-radius" | "border-start-start-radius" => {
            st.border_radii[0] = src.border_radii[0];
        }
        "border-top-right-radius" | "border-start-end-radius" => {
            st.border_radii[1] = src.border_radii[1];
        }
        "border-bottom-right-radius" | "border-end-end-radius" => {
            st.border_radii[2] = src.border_radii[2];
        }
        "border-bottom-left-radius" | "border-end-start-radius" => {
            st.border_radii[3] = src.border_radii[3];
        }
        "width" | "inline-size" => {
            st.width = src.width;
            copy_rare_opt_eq!(st, src, width_calc);
        }
        "max-width" | "max-inline-size" => {
            st.max_width = src.max_width;
            copy_rare_opt_eq!(st, src, max_width_calc);
        }
        "min-width" | "min-inline-size" => {
            st.min_width = src.min_width;
            copy_rare_opt_eq!(st, src, min_width_calc);
        }
        "height" | "block-size" => {
            st.height = src.height;
            copy_rare_opt_eq!(st, src, height_calc);
        }
        "max-height" | "max-block-size" => {
            st.max_height = src.max_height;
            copy_rare_opt_eq!(st, src, max_height_calc);
        }
        "min-height" | "min-block-size" => {
            st.min_height = src.min_height;
            copy_rare_opt_eq!(st, src, min_height_calc);
        }
        "flex-direction" => st.flex_dir = src.flex_dir,
        "flex-wrap" => st.flex_wrap = src.flex_wrap,
        "flex-grow" => st.flex_grow = src.flex_grow,
        "flex-shrink" => st.flex_shrink = src.flex_shrink,
        "flex-basis" => {
            st.flex_basis = src.flex_basis;
            copy_rare_opt_eq!(st, src, flex_basis_calc);
        }
        "flex" => {
            st.flex_grow = src.flex_grow;
            st.flex_shrink = src.flex_shrink;
            st.flex_basis = src.flex_basis;
            copy_rare_opt_eq!(st, src, flex_basis_calc);
        }
        "order" => st.order = src.order,
        "justify-content" | "place-content" => st.justify = src.justify,
        "align-items" => st.align = src.align,
        "justify-items" => st.justify_items = src.justify_items,
        "place-items" => {
            st.align = src.align;
            st.justify_items = src.justify_items;
        }
        "justify-self" => st.justify_self = src.justify_self,
        "align-self" => st.align_self = src.align_self,
        "place-self" => {
            st.align_self = src.align_self;
            st.justify_self = src.justify_self;
        }
        "gap" => {
            st.row_gap = src.row_gap;
            st.col_gap = src.col_gap;
        }
        "column-gap" => st.col_gap = src.col_gap,
        "row-gap" => st.row_gap = src.row_gap,
        "grid-template-columns" => {
            copy_rare_vec!(st, src, grid_template_cols);
            copy_rare_vec!(st, src, grid_col_line_names);
        }
        "grid-template-rows" => {
            copy_rare_vec!(st, src, grid_template_rows);
            copy_rare_vec!(st, src, grid_row_line_names);
        }
        "grid-template-areas" => {
            copy_rare_vec!(st, src, grid_template_areas);
        }
        "grid-template" => {
            copy_rare_vec!(st, src, grid_template_cols);
            copy_rare_vec!(st, src, grid_template_rows);
            copy_rare_vec!(st, src, grid_col_line_names);
            copy_rare_vec!(st, src, grid_row_line_names);
            copy_rare_vec!(st, src, grid_template_areas);
        }
        "grid-auto-rows" => copy_rare_opt_eq!(st, src, grid_auto_rows),
        "grid-column" => {
            if let Some(sr) = src.rare.as_deref() {
                if sr.grid_col != GridPlacement::default() {
                    st.rare_mut().grid_col = sr.grid_col.clone();
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.grid_col = GridPlacement::default();
                }
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_col = GridPlacement::default();
            }
        }
        "grid-row" => {
            if let Some(sr) = src.rare.as_deref() {
                if sr.grid_row != GridPlacement::default() {
                    st.rare_mut().grid_row = sr.grid_row.clone();
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.grid_row = GridPlacement::default();
                }
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row = GridPlacement::default();
            }
        }
        "grid-column-start" => {
            let line = src
                .rare
                .as_deref()
                .map_or(GridLine::Auto, |r| r.grid_col.start.clone());
            if line != GridLine::Auto {
                st.rare_mut().grid_col.start = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_col.start = GridLine::Auto;
            }
        }
        "grid-column-end" => {
            let line = src
                .rare
                .as_deref()
                .map_or(GridLine::Auto, |r| r.grid_col.end.clone());
            if line != GridLine::Auto {
                st.rare_mut().grid_col.end = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_col.end = GridLine::Auto;
            }
        }
        "grid-row-start" => {
            let line = src
                .rare
                .as_deref()
                .map_or(GridLine::Auto, |r| r.grid_row.start.clone());
            if line != GridLine::Auto {
                st.rare_mut().grid_row.start = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row.start = GridLine::Auto;
            }
        }
        "grid-row-end" => {
            let line = src
                .rare
                .as_deref()
                .map_or(GridLine::Auto, |r| r.grid_row.end.clone());
            if line != GridLine::Auto {
                st.rare_mut().grid_row.end = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row.end = GridLine::Auto;
            }
        }
        "grid-area" => {
            if let Some(sr) = src.rare.as_deref() {
                if sr.grid_row != GridPlacement::default() || sr.grid_col != GridPlacement::default() {
                    let r = st.rare_mut();
                    r.grid_row = sr.grid_row.clone();
                    r.grid_col = sr.grid_col.clone();
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.grid_row = GridPlacement::default();
                    r.grid_col = GridPlacement::default();
                }
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row = GridPlacement::default();
                r.grid_col = GridPlacement::default();
            }
        }
        "cursor" => st.cursor = src.cursor,
        "opacity" => st.opacity = src.opacity,
        "transform" => copy_rare_vec!(st, src, transform),
        "transform-origin" => st.transform_origin = src.transform_origin,
        "filter" => copy_rare_vec!(st, src, filters),
        "line-clamp" | "-webkit-line-clamp" => {
            st.line_clamp = src.line_clamp;
            st.line_clamp_standard = src.line_clamp_standard;
        }
        "-webkit-box-orient" => st.webkit_box_vertical = src.webkit_box_vertical,
        "border-collapse" => st.border_collapse = src.border_collapse,
        "border-spacing" => {
            st.border_spacing_x = src.border_spacing_x;
            st.border_spacing_y = src.border_spacing_y;
        }
        "container-type" => st.container_type = src.container_type,
        "container-name" => copy_rare_opt_eq!(st, src, container_name),
        "container" => {
            st.container_type = src.container_type;
            copy_rare_opt_eq!(st, src, container_name);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_decl(
    st: &mut ComputedStyle,
    prop: &str,
    val: &str,
    parent: &ComputedStyle,
    dark: bool,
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
    if prop == "all" {
        let saved_vars = std::mem::take(&mut st.vars);
        match vl.as_str() {
            "initial" => *st = ComputedStyle::default(),
            "inherit" => *st = parent.clone(),
            "unset" | "revert" | "revert-layer" => *st = ComputedStyle::inherit_from(parent),
            _ => {}
        }
        st.vars = saved_vars;
        return;
    }
    if vl == "inherit" {
        copy_prop(st, prop, parent);
        return;
    }
    if vl == "initial" {
        let def = ComputedStyle::default();
        copy_prop(st, prop, &def);
        return;
    }
    if vl == "unset" || vl == "revert" || vl == "revert-layer" {
        if is_inherited_prop(prop) {
            copy_prop(st, prop, parent);
        } else {
            let def = ComputedStyle::default();
            copy_prop(st, prop, &def);
        }
        return;
    }
    match prop {
        "display" => match vl.as_str() {
            "none" => {
                st.display = Display::None;
                st.webkit_box = false;
            }
            "block" | "flow-root" => {
                st.display = Display::Block;
                st.webkit_box = false;
            }
            "inline" => {
                st.display = Display::Inline;
                st.webkit_box = false;
            }
            "inline-block" => {
                st.display = Display::InlineBlock;
                st.webkit_box = false;
            }
            "flex" => {
                st.display = Display::Flex;
                st.webkit_box = false;
            }
            "inline-flex" => {
                st.display = Display::InlineFlex;
                st.webkit_box = false;
            }
            "grid" => {
                st.display = Display::Grid;
                st.webkit_box = false;
            }
            "inline-grid" => {
                st.display = Display::InlineGrid;
                st.webkit_box = false;
            }
            "table" => {
                st.display = Display::Table;
                st.webkit_box = false;
            }
            "table-row" => {
                st.display = Display::TableRow;
                st.webkit_box = false;
            }
            "table-cell" => {
                st.display = Display::TableCell;
                st.webkit_box = false;
            }
            "list-item" => {
                st.display = Display::ListItem;
                st.webkit_box = false;
            }
            "contents" => {
                st.display = Display::Contents;
                st.webkit_box = false;
            }
            "-webkit-box" => {
                st.display = Display::Block;
                st.webkit_box = true;
            }
            "-webkit-inline-box" => {
                st.display = Display::InlineBlock;
                st.webkit_box = true;
            }
            _ => {}
        },
        "position" => {
            st.position = match vl.as_str() {
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => Position::Static,
            };
        }
        "top" | "inset-block-start" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.top = sz;
            set_rare_calc!(st, top_calc, calc);
        }
        "right" | "inset-inline-end" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.right = sz;
            set_rare_calc!(st, right_calc, calc);
        }
        "bottom" | "inset-block-end" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.bottom = sz;
            set_rare_calc!(st, bottom_calc, calc);
        }
        "left" | "inset-inline-start" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.left = sz;
            set_rare_calc!(st, left_calc, calc);
        }
        "inset-inline" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let (l, lc) = parse_size_and_calc(first, em, rem, vw, vh);
                let (r, rc) = toks
                    .get(1)
                    .map(|t| parse_size_and_calc(t, em, rem, vw, vh))
                    .unwrap_or_else(|| (l, lc.clone()));
                st.left = l;
                set_rare_calc!(st, left_calc, lc);
                st.right = r;
                set_rare_calc!(st, right_calc, rc);
            }
        }
        "inset-block" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let (t, tc) = parse_size_and_calc(first, em, rem, vw, vh);
                let (b, bc) = toks
                    .get(1)
                    .map(|tok| parse_size_and_calc(tok, em, rem, vw, vh))
                    .unwrap_or_else(|| (t, tc.clone()));
                st.top = t;
                set_rare_calc!(st, top_calc, tc);
                st.bottom = b;
                set_rare_calc!(st, bottom_calc, bc);
            }
        }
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
                    set_rare_calc!(st, top_calc, ac.clone());
                    set_rare_calc!(st, right_calc, ac.clone());
                    set_rare_calc!(st, bottom_calc, ac.clone());
                    set_rare_calc!(st, left_calc, ac);
                }
                2 => {
                    let ((tb, tbc), (lr, lrc)) = (sz(0), sz(1));
                    st.top = tb;
                    st.right = lr;
                    st.bottom = tb;
                    st.left = lr;
                    set_rare_calc!(st, top_calc, tbc.clone());
                    set_rare_calc!(st, right_calc, lrc.clone());
                    set_rare_calc!(st, bottom_calc, tbc);
                    set_rare_calc!(st, left_calc, lrc);
                }
                3 => {
                    let (t, tc) = sz(0);
                    let (lr, lrc) = sz(1);
                    let (b, bc) = sz(2);
                    st.top = t;
                    st.right = lr;
                    st.left = lr;
                    st.bottom = b;
                    set_rare_calc!(st, top_calc, tc);
                    set_rare_calc!(st, right_calc, lrc.clone());
                    set_rare_calc!(st, left_calc, lrc);
                    set_rare_calc!(st, bottom_calc, bc);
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
                    set_rare_calc!(st, top_calc, tc);
                    set_rare_calc!(st, right_calc, rc);
                    set_rare_calc!(st, bottom_calc, bc);
                    set_rare_calc!(st, left_calc, lc);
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
            let mut it = vl.split_ascii_whitespace();
            if let (Some(first), second, None) = (it.next(), it.next(), it.next()) {
                let ox = parse_overflow(first);
                let oy = second.map_or(ox, parse_overflow);
                st.overflow_x = ox;
                st.overflow_y = oy;
            }
        }
        "overflow-x" => st.overflow_x = parse_overflow(&vl),
        "overflow-y" => st.overflow_y = parse_overflow(&vl),
        "color" => {
            if let Some(c) = parse_color_ctx(v, Some(parent.color), dark, 0) {
                st.color = c;
            }
        }
        "color-scheme" => {
            if let Some(cs) = parse_color_scheme(v) {
                st.color_scheme = cs;
            }
        }
        "mask-image" | "-webkit-mask-image" => {
            if let Some((has_mask, opt_url)) = parse_mask_image_value(v, false) {
                st.has_mask_image = has_mask;
                if let Some(u) = opt_url {
                    st.rare_mut().mask_image = Some(u);
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.mask_image = None;
                }
            }
        }
        "mask" | "-webkit-mask" => {
            if let Some((has_mask, opt_url)) = parse_mask_image_value(v, true) {
                st.has_mask_image = has_mask;
                if let Some(u) = opt_url {
                    st.rare_mut().mask_image = Some(u);
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.mask_image = None;
                }
            }
        }
        "background-color" => {
            if let Some(c) = parse_color_with_current(v, st.color, dark) {
                st.background = c;
            }
        }
        "background-image" => {
            if vl == "none" {
                if let Some(r) = st.rare.as_deref_mut() {
                    r.background_image = BackgroundImage::None;
                }
            } else if let Some(img) = parse_background_image(v, st.color, dark) {
                if !matches!(img, BackgroundImage::None) {
                    st.rare_mut().background_image = img;
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.background_image = BackgroundImage::None;
                }
            }
        }
        "background-size" => {
            if let Some(sz) = parse_bg_size(v, em, rem, vw, vh) {
                if sz != BgSize::Auto {
                    st.rare_mut().background_size = sz;
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.background_size = BgSize::Auto;
                }
            }
        }
        "background-repeat" => {
            if let Some(rep) = parse_bg_repeat(&vl) {
                st.background_repeat = rep;
            }
        }
        "background-position" => {
            if let Some((px, py)) = parse_bg_position(v, em, rem, vw, vh) {
                if px != BgPos::Pct(0.0) || py != BgPos::Pct(0.0) {
                    let r = st.rare_mut();
                    r.bg_pos_x = px;
                    r.bg_pos_y = py;
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.bg_pos_x = BgPos::Pct(0.0);
                    r.bg_pos_y = BgPos::Pct(0.0);
                }
            }
        }
        "background-position-x" => {
            if let Some(px) = parse_bg_pos_axis(v, false, em, rem, vw, vh) {
                if px != BgPos::Pct(0.0) {
                    st.rare_mut().bg_pos_x = px;
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.bg_pos_x = BgPos::Pct(0.0);
                }
            }
        }
        "background-position-y" => {
            if let Some(py) = parse_bg_pos_axis(v, true, em, rem, vw, vh) {
                if py != BgPos::Pct(0.0) {
                    st.rare_mut().bg_pos_y = py;
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.bg_pos_y = BgPos::Pct(0.0);
                }
            }
        }
        "fill" => {
            if let Some(paint) = parse_svg_paint(v, dark) {
                st.rare_mut().svg_fill = Some(paint);
            }
        }
        "stroke" => {
            if let Some(paint) = parse_svg_paint(v, dark) {
                st.rare_mut().svg_stroke = Some(paint);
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
                st.background_repeat = BgRepeat::Repeat;
                if let Some(r) = st.rare.as_deref_mut() {
                    r.background_image = BackgroundImage::None;
                    r.background_size = BgSize::Auto;
                    r.bg_pos_x = BgPos::Pct(0.0);
                    r.bg_pos_y = BgPos::Pct(0.0);
                }
            } else {
                let mut found_color = None;
                let mut found_image = None;
                let mut found_repeat = None;
                let mut found_pos: Option<(BgPos, BgPos)> = None;
                let mut found_size: Option<BgSize> = None;
                let mut found_keyword = false;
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
                        if matches!(
                            tl.as_str(),
                            "none" | "scroll" | "fixed" | "local" | "border-box" | "padding-box" | "content-box"
                        ) {
                            found_keyword = true;
                            idx += 1;
                            continue;
                        }
                        if found_image.is_none() {
                            if let Some(img) = parse_background_image_token(tok, st.color, dark) {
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
                            if let Some(c) = parse_color_with_current(tok, st.color, dark) {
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
                if found_color.is_some()
                    || found_image.is_some()
                    || found_repeat.is_some()
                    || found_pos.is_some()
                    || found_size.is_some()
                    || found_keyword
                {
                    st.background = found_color.unwrap_or(Color::TRANSPARENT);
                    st.background_repeat = found_repeat.unwrap_or(BgRepeat::Repeat);
                    let img = found_image.unwrap_or(BackgroundImage::None);
                    let sz = found_size.unwrap_or(BgSize::Auto);
                    let (px, py) = found_pos.unwrap_or((BgPos::Pct(0.0), BgPos::Pct(0.0)));
                    if !matches!(img, BackgroundImage::None)
                        || sz != BgSize::Auto
                        || px != BgPos::Pct(0.0)
                        || py != BgPos::Pct(0.0)
                    {
                        let r = st.rare_mut();
                        r.background_image = img;
                        r.background_size = sz;
                        r.bg_pos_x = px;
                        r.bg_pos_y = py;
                    } else if let Some(r) = st.rare.as_deref_mut() {
                        r.background_image = BackgroundImage::None;
                        r.background_size = BgSize::Auto;
                        r.bg_pos_x = BgPos::Pct(0.0);
                        r.bg_pos_y = BgPos::Pct(0.0);
                    }
                }
            }
        }
        "box-shadow" => {
            if vl == "none" {
                if let Some(r) = st.rare.as_deref_mut() {
                    r.box_shadows.clear();
                }
            } else {
                let shadows = parse_box_shadows(v, st.color, dark, em, rem, vw, vh);
                if !shadows.is_empty() {
                    st.rare_mut().box_shadows = shadows;
                }
            }
        }
        "content" => {
            if let Some(c) = parse_content(v) {
                st.rare_mut().content = Some(c);
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.content = None;
            }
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
            st.font_family = Arc::from(fams);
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
        "white-space" => match vl.as_str() {
            "normal" => st.white_space = WhiteSpace::Normal,
            "pre" => st.white_space = WhiteSpace::Pre,
            "pre-wrap" | "break-spaces" => st.white_space = WhiteSpace::PreWrap,
            "pre-line" => st.white_space = WhiteSpace::PreLine,
            "nowrap" => st.white_space = WhiteSpace::NoWrap,
            _ => {}
        },
        "list-style" | "list-style-type" => {
            if let Some(is_none) = parse_list_style_none(prop, v, &vl) {
                st.list_style_none = is_none;
            }
        }
        "margin" => {
            let (edges, auto_l, auto_r) = parse_shorthand_edges(v, em, rem, vw, vh);
            st.margin = edges;
            st.margin_auto_left = auto_l;
            st.margin_auto_right = auto_r;
            st.margin_auto_x = auto_l && auto_r;
        }
        "margin-top" | "margin-block-start" => {
            if vl == "auto" {
                st.margin.top = 0.0;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.top = px;
            }
        }
        "margin-right" | "margin-inline-end" => {
            if vl == "auto" {
                st.margin_auto_right = true;
                st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.right = px;
                st.margin_auto_right = false;
                st.margin_auto_x = false;
            }
        }
        "margin-bottom" | "margin-block-end" => {
            if vl == "auto" {
                st.margin.bottom = 0.0;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.bottom = px;
            }
        }
        "margin-left" | "margin-inline-start" => {
            if vl == "auto" {
                st.margin_auto_left = true;
                st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
            } else if let Some(px) = parse_len(v, em, rem, vw, vh) {
                st.margin.left = px;
                st.margin_auto_left = false;
                st.margin_auto_x = false;
            }
        }
        "margin-inline" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if first.eq_ignore_ascii_case("auto") {
                    st.margin.left = 0.0;
                    st.margin_auto_left = true;
                } else if let Some(px) = parse_len(first, em, rem, vw, vh) {
                    st.margin.left = px;
                    st.margin_auto_left = false;
                }
                if second.eq_ignore_ascii_case("auto") {
                    st.margin.right = 0.0;
                    st.margin_auto_right = true;
                } else if let Some(px) = parse_len(second, em, rem, vw, vh) {
                    st.margin.right = px;
                    st.margin_auto_right = false;
                }
                st.margin_auto_x = st.margin_auto_left && st.margin_auto_right;
            }
        }
        "margin-block" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if first.eq_ignore_ascii_case("auto") {
                    st.margin.top = 0.0;
                } else if let Some(px) = parse_len(first, em, rem, vw, vh) {
                    st.margin.top = px;
                }
                if second.eq_ignore_ascii_case("auto") {
                    st.margin.bottom = 0.0;
                } else if let Some(px) = parse_len(second, em, rem, vw, vh) {
                    st.margin.bottom = px;
                }
            }
        }
        "padding" => {
            if let Some((px_edges, pct_edges)) = parse_padding_shorthand(v, em, rem, vw, vh) {
                st.padding = px_edges;
                st.padding_pct = pct_edges;
            }
        }
        "padding-top" | "padding-block-start" => {
            if let Some((px, pct)) = parse_padding_val(v, em, rem, vw, vh) {
                st.padding.top = px;
                st.padding_pct.top = pct;
            }
        }
        "padding-right" | "padding-inline-end" => {
            if let Some((px, pct)) = parse_padding_val(v, em, rem, vw, vh) {
                st.padding.right = px;
                st.padding_pct.right = pct;
            }
        }
        "padding-bottom" | "padding-block-end" => {
            if let Some((px, pct)) = parse_padding_val(v, em, rem, vw, vh) {
                st.padding.bottom = px;
                st.padding_pct.bottom = pct;
            }
        }
        "padding-left" | "padding-inline-start" => {
            if let Some((px, pct)) = parse_padding_val(v, em, rem, vw, vh) {
                st.padding.left = px;
                st.padding_pct.left = pct;
            }
        }
        "padding-inline" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if let Some((px, pct)) = parse_padding_val(first, em, rem, vw, vh) {
                    st.padding.left = px;
                    st.padding_pct.left = pct;
                }
                if let Some((px, pct)) = parse_padding_val(second, em, rem, vw, vh) {
                    st.padding.right = px;
                    st.padding_pct.right = pct;
                }
            }
        }
        "padding-block" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if let Some((px, pct)) = parse_padding_val(first, em, rem, vw, vh) {
                    st.padding.top = px;
                    st.padding_pct.top = pct;
                }
                if let Some((px, pct)) = parse_padding_val(second, em, rem, vw, vh) {
                    st.padding.bottom = px;
                    st.padding_pct.bottom = pct;
                }
            }
        }
        "box-sizing" => st.box_sizing_border = vl == "border-box",
        "border" => {
            let (w, c) = parse_border(v, st.color, dark, em, rem, vw, vh);
            st.border_width = Edges { top: w, right: w, bottom: w, left: w };
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors = [col; 4];
            }
        }
        "border-top" | "border-block-start" => {
            let (w, c) = parse_border(v, st.color, dark, em, rem, vw, vh);
            st.border_width.top = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[0] = col;
            }
        }
        "border-right" | "border-inline-end" => {
            let (w, c) = parse_border(v, st.color, dark, em, rem, vw, vh);
            st.border_width.right = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[1] = col;
            }
        }
        "border-bottom" | "border-block-end" => {
            let (w, c) = parse_border(v, st.color, dark, em, rem, vw, vh);
            st.border_width.bottom = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[2] = col;
            }
        }
        "border-left" | "border-inline-start" => {
            let (w, c) = parse_border(v, st.color, dark, em, rem, vw, vh);
            st.border_width.left = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[3] = col;
            }
        }
        "border-inline" => {
            let (w, c) = parse_border(v, st.color, dark, em, rem, vw, vh);
            st.border_width.left = w;
            st.border_width.right = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[3] = col;
                st.border_colors[1] = col;
            }
        }
        "border-block" => {
            let (w, c) = parse_border(v, st.color, dark, em, rem, vw, vh);
            st.border_width.top = w;
            st.border_width.bottom = w;
            if let Some(col) = c {
                st.border_color = col;
                st.border_colors[0] = col;
                st.border_colors[2] = col;
            }
        }
        "border-width" => {
            let ws: Vec<f32> = split_ws_top_level(v)
                .into_iter()
                .filter_map(|t| parse_border_width_val(t, em, rem, vw, vh))
                .collect();
            match ws.as_slice() {
                [a] => st.border_width = Edges { top: *a, right: *a, bottom: *a, left: *a },
                [tb, lr] => st.border_width = Edges { top: *tb, right: *lr, bottom: *tb, left: *lr },
                [t, lr, b] => st.border_width = Edges { top: *t, right: *lr, bottom: *b, left: *lr },
                [t, r, b, l, ..] => st.border_width = Edges { top: *t, right: *r, bottom: *b, left: *l },
                [] => {}
            }
        }
        "border-top-width" | "border-block-start-width" => {
            if let Some(w) = parse_border_width_val(v, em, rem, vw, vh) {
                st.border_width.top = w;
            }
        }
        "border-right-width" | "border-inline-end-width" => {
            if let Some(w) = parse_border_width_val(v, em, rem, vw, vh) {
                st.border_width.right = w;
            }
        }
        "border-bottom-width" | "border-block-end-width" => {
            if let Some(w) = parse_border_width_val(v, em, rem, vw, vh) {
                st.border_width.bottom = w;
            }
        }
        "border-left-width" | "border-inline-start-width" => {
            if let Some(w) = parse_border_width_val(v, em, rem, vw, vh) {
                st.border_width.left = w;
            }
        }
        "border-inline-width" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if let Some(w) = parse_border_width_val(first, em, rem, vw, vh) {
                    st.border_width.left = w;
                }
                if let Some(w) = parse_border_width_val(second, em, rem, vw, vh) {
                    st.border_width.right = w;
                }
            }
        }
        "border-block-width" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if let Some(w) = parse_border_width_val(first, em, rem, vw, vh) {
                    st.border_width.top = w;
                }
                if let Some(w) = parse_border_width_val(second, em, rem, vw, vh) {
                    st.border_width.bottom = w;
                }
            }
        }
        "border-style" => {
            let toks = split_ws_top_level(v);
            match toks.as_slice() {
                [a] => {
                    if is_border_style_none(a) {
                        st.border_width = Edges::default();
                    }
                }
                [tb, lr] => {
                    if is_border_style_none(tb) {
                        st.border_width.top = 0.0;
                        st.border_width.bottom = 0.0;
                    }
                    if is_border_style_none(lr) {
                        st.border_width.right = 0.0;
                        st.border_width.left = 0.0;
                    }
                }
                [t, lr, b] => {
                    if is_border_style_none(t) {
                        st.border_width.top = 0.0;
                    }
                    if is_border_style_none(lr) {
                        st.border_width.right = 0.0;
                        st.border_width.left = 0.0;
                    }
                    if is_border_style_none(b) {
                        st.border_width.bottom = 0.0;
                    }
                }
                [t, r, b, l, ..] => {
                    if is_border_style_none(t) {
                        st.border_width.top = 0.0;
                    }
                    if is_border_style_none(r) {
                        st.border_width.right = 0.0;
                    }
                    if is_border_style_none(b) {
                        st.border_width.bottom = 0.0;
                    }
                    if is_border_style_none(l) {
                        st.border_width.left = 0.0;
                    }
                }
                [] => {}
            }
        }
        "border-top-style" | "border-block-start-style" => {
            if is_border_style_none(v) {
                st.border_width.top = 0.0;
            }
        }
        "border-right-style" | "border-inline-end-style" => {
            if is_border_style_none(v) {
                st.border_width.right = 0.0;
            }
        }
        "border-bottom-style" | "border-block-end-style" => {
            if is_border_style_none(v) {
                st.border_width.bottom = 0.0;
            }
        }
        "border-left-style" | "border-inline-start-style" => {
            if is_border_style_none(v) {
                st.border_width.left = 0.0;
            }
        }
        "border-inline-style" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if is_border_style_none(first) {
                    st.border_width.left = 0.0;
                }
                if is_border_style_none(second) {
                    st.border_width.right = 0.0;
                }
            }
        }
        "border-block-style" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                if is_border_style_none(first) {
                    st.border_width.top = 0.0;
                }
                if is_border_style_none(second) {
                    st.border_width.bottom = 0.0;
                }
            }
        }
        "border-color" => {
            let cols: Vec<Color> = split_ws_top_level(v)
                .into_iter()
                .filter_map(|t| parse_color_with_current(t, st.color, dark))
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
        "border-top-color" | "border-block-start-color" => {
            if let Some(c) = parse_color_with_current(v, st.color, dark) {
                st.border_colors[0] = c;
                st.border_color = c;
            }
        }
        "border-right-color" | "border-inline-end-color" => {
            if let Some(c) = parse_color_with_current(v, st.color, dark) {
                st.border_colors[1] = c;
                st.border_color = c;
            }
        }
        "border-bottom-color" | "border-block-end-color" => {
            if let Some(c) = parse_color_with_current(v, st.color, dark) {
                st.border_colors[2] = c;
                st.border_color = c;
            }
        }
        "border-left-color" | "border-inline-start-color" => {
            if let Some(c) = parse_color_with_current(v, st.color, dark) {
                st.border_colors[3] = c;
                st.border_color = c;
            }
        }
        "border-inline-color" => {
            let cols: Vec<Color> = split_ws_top_level(v)
                .into_iter()
                .filter_map(|t| parse_color_with_current(t, st.color, dark))
                .collect();
            if let Some(&first) = cols.first() {
                let second = cols.get(1).copied().unwrap_or(first);
                st.border_colors[3] = first;
                st.border_colors[1] = second;
                st.border_color = first;
            }
        }
        "border-block-color" => {
            let cols: Vec<Color> = split_ws_top_level(v)
                .into_iter()
                .filter_map(|t| parse_color_with_current(t, st.color, dark))
                .collect();
            if let Some(&first) = cols.first() {
                let second = cols.get(1).copied().unwrap_or(first);
                st.border_colors[0] = first;
                st.border_colors[2] = second;
                st.border_color = first;
            }
        }
        "border-radius" => {
            let before_slash = v.split('/').next().unwrap_or(v);
            let vals: Vec<CssCornerRadius> = split_ws_top_level(before_slash)
                .into_iter()
                .filter_map(|t| parse_corner_radius_token(t.trim(), em, rem, vw, vh))
                .collect();
            match vals.as_slice() {
                [a] => st.border_radii = [*a; 4],
                [a, b] => st.border_radii = [*a, *b, *a, *b],
                [a, b, c] => st.border_radii = [*a, *b, *c, *b],
                [a, b, c, d, ..] => st.border_radii = [*a, *b, *c, *d],
                [] => {}
            }
        }
        "border-top-left-radius" | "border-start-start-radius" => {
            let before_slash = v.split('/').next().unwrap_or(v);
            if let Some(tok) = split_ws_top_level(before_slash).first().copied() {
                if let Some(cr) = parse_corner_radius_token(tok.trim(), em, rem, vw, vh) {
                    st.border_radii[0] = cr;
                }
            }
        }
        "border-top-right-radius" | "border-start-end-radius" => {
            let before_slash = v.split('/').next().unwrap_or(v);
            if let Some(tok) = split_ws_top_level(before_slash).first().copied() {
                if let Some(cr) = parse_corner_radius_token(tok.trim(), em, rem, vw, vh) {
                    st.border_radii[1] = cr;
                }
            }
        }
        "border-bottom-right-radius" | "border-end-end-radius" => {
            let before_slash = v.split('/').next().unwrap_or(v);
            if let Some(tok) = split_ws_top_level(before_slash).first().copied() {
                if let Some(cr) = parse_corner_radius_token(tok.trim(), em, rem, vw, vh) {
                    st.border_radii[2] = cr;
                }
            }
        }
        "border-bottom-left-radius" | "border-end-start-radius" => {
            let before_slash = v.split('/').next().unwrap_or(v);
            if let Some(tok) = split_ws_top_level(before_slash).first().copied() {
                if let Some(cr) = parse_corner_radius_token(tok.trim(), em, rem, vw, vh) {
                    st.border_radii[3] = cr;
                }
            }
        }
        "width" | "inline-size" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.width = sz;
            set_rare_calc!(st, width_calc, calc);
        }
        "max-width" | "max-inline-size" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.max_width = sz;
            set_rare_calc!(st, max_width_calc, calc);
        }
        "min-width" | "min-inline-size" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.min_width = sz;
            set_rare_calc!(st, min_width_calc, calc);
        }
        "height" | "block-size" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.height = sz;
            set_rare_calc!(st, height_calc, calc);
        }
        "max-height" | "max-block-size" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.max_height = sz;
            set_rare_calc!(st, max_height_calc, calc);
        }
        "min-height" | "min-block-size" => {
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.min_height = sz;
            set_rare_calc!(st, min_height_calc, calc);
        }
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
            let (sz, calc) = parse_size_and_calc(v, em, rem, vw, vh);
            st.flex_basis = sz;
            set_rare_calc!(st, flex_basis_calc, calc);
        }
        "order" => {
            if let Ok(ord) = vl.parse::<i32>() {
                st.order = ord;
            }
        }
        "flex" => apply_flex_shorthand(st, v, &vl, em, rem, vw, vh),
        "justify-content" => st.justify = parse_justify_content(&vl),
        "align-items" => st.align = parse_align(&vl),
        "justify-items" => st.justify_items = parse_align(&vl),
        "place-items" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                st.align = parse_align(&first.to_ascii_lowercase());
                st.justify_items = parse_align(&second.to_ascii_lowercase());
            }
        }
        "place-content" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                st.justify = parse_justify_content(&second.to_ascii_lowercase());
            }
        }
        "justify-self" => st.justify_self = if vl == "auto" { None } else { Some(parse_align(&vl)) },
        "align-self" => st.align_self = if vl == "auto" { None } else { Some(parse_align(&vl)) },
        "place-self" => {
            let toks = split_ws_top_level(v);
            if let Some(&first) = toks.first() {
                let second = toks.get(1).copied().unwrap_or(first);
                let fl = first.to_ascii_lowercase();
                let sl = second.to_ascii_lowercase();
                st.align_self = if fl == "auto" { None } else { Some(parse_align(&fl)) };
                st.justify_self = if sl == "auto" { None } else { Some(parse_align(&sl)) };
            }
        }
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
        "grid-template-columns" => {
            let (tracks, names) = parse_grid_tracks_with_names(v, em, rem, vw, vh, 0);
            if !tracks.is_empty() || !names.is_empty() {
                let r = st.rare_mut();
                r.grid_template_cols = tracks;
                r.grid_col_line_names = names;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_template_cols.clear();
                r.grid_col_line_names.clear();
            }
        }
        "grid-template-rows" => {
            let (tracks, names) = parse_grid_tracks_with_names(v, em, rem, vw, vh, 0);
            if !tracks.is_empty() || !names.is_empty() {
                let r = st.rare_mut();
                r.grid_template_rows = tracks;
                r.grid_row_line_names = names;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_template_rows.clear();
                r.grid_row_line_names.clear();
            }
        }
        "grid-template-areas" => {
            if let Some(areas) = parse_grid_template_areas(v) {
                if !areas.is_empty() {
                    st.rare_mut().grid_template_areas = areas;
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.grid_template_areas.clear();
                }
            }
        }
        "grid-template" => apply_grid_template_shorthand(st, v, em, rem, vw, vh),
        "grid-auto-rows" => {
            if let Some(tr) = parse_grid_tracks(v, em, rem, vw, vh, 0).into_iter().next() {
                st.rare_mut().grid_auto_rows = Some(tr);
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_auto_rows = None;
            }
        }
        "grid-column" => {
            let p = parse_grid_placement(v);
            if p != GridPlacement::default() {
                st.rare_mut().grid_col = p;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_col = GridPlacement::default();
            }
        }
        "grid-row" => {
            let p = parse_grid_placement(v);
            if p != GridPlacement::default() {
                st.rare_mut().grid_row = p;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row = GridPlacement::default();
            }
        }
        "grid-column-start" => {
            let line = parse_grid_line(v);
            if line != GridLine::Auto {
                st.rare_mut().grid_col.start = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_col.start = GridLine::Auto;
            }
        }
        "grid-column-end" => {
            let line = parse_grid_line(v);
            if line != GridLine::Auto {
                st.rare_mut().grid_col.end = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_col.end = GridLine::Auto;
            }
        }
        "grid-row-start" => {
            let line = parse_grid_line(v);
            if line != GridLine::Auto {
                st.rare_mut().grid_row.start = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row.start = GridLine::Auto;
            }
        }
        "grid-row-end" => {
            let line = parse_grid_line(v);
            if line != GridLine::Auto {
                st.rare_mut().grid_row.end = line;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row.end = GridLine::Auto;
            }
        }
        "grid-area" => {
            let (row, col) = parse_grid_area(v);
            if row != GridPlacement::default() || col != GridPlacement::default() {
                let r = st.rare_mut();
                r.grid_row = row;
                r.grid_col = col;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.grid_row = GridPlacement::default();
                r.grid_col = GridPlacement::default();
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
        "transform" => {
            let ops = parse_transform(v, em, rem, vw, vh);
            if !ops.is_empty() {
                st.rare_mut().transform = ops;
            } else if let Some(r) = st.rare.as_deref_mut() {
                r.transform.clear();
            }
        }
        "transform-origin" => st.transform_origin = parse_transform_origin(v, em, rem, vw, vh),
        "filter" => {
            if let Some(ops) = parse_filter(v, st.color, dark, em, rem, vw, vh) {
                if !ops.is_empty() {
                    st.rare_mut().filters = ops;
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.filters.clear();
                }
            }
        }
        "line-clamp" | "-webkit-line-clamp" => {
            let is_std = prop == "line-clamp";
            if let Some(n) = parse_line_clamp(v, is_std) {
                st.line_clamp = n;
                st.line_clamp_standard = is_std && n > 0;
            }
        }
        "-webkit-box-orient" => match vl.as_str() {
            "vertical" | "block-axis" => st.webkit_box_vertical = true,
            "horizontal" | "inline-axis" => st.webkit_box_vertical = false,
            _ => {}
        },
        "border-collapse" => match vl.as_str() {
            "collapse" => st.border_collapse = true,
            "separate" => st.border_collapse = false,
            _ => {}
        },
        "border-spacing" => {
            let toks = split_ws_top_level(v);
            if toks.len() == 1 {
                if let Some(px) = parse_len(toks[0], em, rem, vw, vh).filter(|&n| n >= 0.0) {
                    st.border_spacing_x = px;
                    st.border_spacing_y = px;
                }
            } else if toks.len() == 2 {
                if let (Some(x), Some(y)) = (
                    parse_len(toks[0], em, rem, vw, vh).filter(|&n| n >= 0.0),
                    parse_len(toks[1], em, rem, vw, vh).filter(|&n| n >= 0.0),
                ) {
                    st.border_spacing_x = x;
                    st.border_spacing_y = y;
                }
            }
        }
        "container-type" => {
            if let Some(ct) = parse_container_type(&vl) {
                st.container_type = ct;
            }
        }
        "container-name" => {
            if let Some(cn) = parse_container_name(v) {
                if let Some(name) = cn {
                    st.rare_mut().container_name = Some(name);
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.container_name = None;
                }
            }
        }
        "container" => {
            if let Some((name_part, type_part)) = v.split_once('/') {
                if let Some(cn) = parse_container_name(name_part.trim()) {
                    if let Some(name) = cn {
                        st.rare_mut().container_name = Some(name);
                    } else if let Some(r) = st.rare.as_deref_mut() {
                        r.container_name = None;
                    }
                }
                if let Some(ct) = parse_container_type(&type_part.trim().to_ascii_lowercase()) {
                    st.container_type = ct;
                }
            } else if let Some(cn) = parse_container_name(v) {
                if let Some(name) = cn {
                    st.rare_mut().container_name = Some(name);
                } else if let Some(r) = st.rare.as_deref_mut() {
                    r.container_name = None;
                }
                st.container_type = ContainerType::Normal;
            }
        }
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

fn parse_justify_content(vl: &str) -> JustifyContent {
    match vl {
        "center" => JustifyContent::Center,
        "flex-end" | "end" | "right" => JustifyContent::End,
        "space-between" => JustifyContent::SpaceBetween,
        "space-around" | "space-evenly" => JustifyContent::SpaceAround,
        _ => JustifyContent::Start,
    }
}

fn parse_list_style_none(prop: &str, v: &str, vl: &str) -> Option<bool> {
    if prop == "list-style-type" {
        return Some(vl == "none");
    }
    let toks = split_ws_top_level(v);
    if toks.is_empty() {
        return None;
    }
    let mut none_count = 0usize;
    let mut has_explicit_type = false;
    let mut has_image_url = false;
    for tok in toks {
        let tl = tok.to_ascii_lowercase();
        match tl.as_str() {
            "inside" | "outside" => {}
            "none" => none_count += 1,
            _ if tl.starts_with("url(") => has_image_url = true,
            _ => has_explicit_type = true,
        }
    }
    if has_explicit_type {
        Some(false)
    } else if none_count > 0 && (!has_image_url || none_count >= 2) {
        Some(true)
    } else {
        Some(false)
    }
}

fn parse_border_width_val(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<f32> {
    match tok.trim().to_ascii_lowercase().as_str() {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => parse_len(tok, em, rem, vw, vh).map(|px| px.max(0.0)),
    }
}

fn is_border_style_none(tok: &str) -> bool {
    let t = tok.trim();
    t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("hidden")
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

fn parse_svg_paint(v: &str, dark: bool) -> Option<String> {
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
    if let Some(c) = parse_color_ctx(t, None, dark, 0) {
        return Some(format_svg_paint_color(c));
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
                i = next_after_escape(raw, i);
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

enum GridTrackTok<'a> {
    LineNames(&'a str),
    Track(&'a str),
}

fn tokenize_grid_track_list(v: &str) -> Vec<GridTrackTok<'_>> {
    let mut out = Vec::new();
    let b = v.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'[' {
            let start = i + 1;
            i += 1;
            while i < b.len() && b[i] != b']' {
                if b[i] == b'\\' {
                    i = next_after_escape(v, i);
                    continue;
                }
                i += 1;
            }
            out.push(GridTrackTok::LineNames(&v[start..i]));
            if i < b.len() && b[i] == b']' {
                i += 1;
            }
            continue;
        }
        let start = i;
        let mut parens = 0i32;
        let mut quote: Option<u8> = None;
        while i < b.len() {
            if b[i] == b'\\' {
                i = next_after_escape(v, i);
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
                b'[' if parens == 0 => break,
                c if c.is_ascii_whitespace() && parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if i > start {
            out.push(GridTrackTok::Track(&v[start..i]));
        }
    }
    out
}

fn push_grid_line_names(raw: &str, line_num: usize, out: &mut Vec<(String, usize)>) {
    for name in raw.split_ascii_whitespace() {
        if out.len() >= MAX_GRID_LINE_NAMES {
            break;
        }
        if !name.is_empty() && !name.eq_ignore_ascii_case("span") {
            out.push((name.to_string(), line_num));
        }
    }
}

fn parse_grid_tracks(v: &str, em: f32, rem: f32, vw: f32, vh: f32, depth: usize) -> Vec<GridTrack> {
    parse_grid_tracks_with_names(v, em, rem, vw, vh, depth).0
}

fn parse_grid_tracks_with_names(
    v: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
    depth: usize,
) -> (Vec<GridTrack>, Vec<(String, usize)>) {
    let mut out = Vec::new();
    let mut names = Vec::new();
    parse_grid_tracks_into(v, em, rem, vw, vh, depth, &mut out, &mut names);
    (out, names)
}

#[allow(clippy::too_many_arguments)]
fn parse_grid_tracks_into(
    v: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
    depth: usize,
    out: &mut Vec<GridTrack>,
    line_names: &mut Vec<(String, usize)>,
) {
    if depth >= MAX_CSS_DEPTH || out.len() >= MAX_GRID_TRACKS {
        return;
    }
    let vl = v.trim();
    if vl.eq_ignore_ascii_case("none") {
        return;
    }
    for tok in tokenize_grid_track_list(vl) {
        match tok {
            GridTrackTok::LineNames(raw) => {
                push_grid_line_names(raw, out.len() + 1, line_names);
            }
            GridTrackTok::Track(tok) => {
                if out.len() >= MAX_GRID_TRACKS {
                    break;
                }
                if let Some(inner) = strip_prefix_ascii_ci(tok, "repeat(").and_then(|r| r.strip_suffix(')')) {
                    let parts = split_top_level(inner, ',');
                    if parts.len() == 2 {
                        let count_s = parts[0].trim();
                        if count_s.eq_ignore_ascii_case("auto-fill")
                            || count_s.eq_ignore_ascii_case("auto-fit")
                        {
                            let mut sub = Vec::new();
                            let mut sub_names = Vec::new();
                            parse_grid_tracks_into(
                                parts[1].trim(),
                                em,
                                rem,
                                vw,
                                vh,
                                depth + 1,
                                &mut sub,
                                &mut sub_names,
                            );
                            if let Some(first) = sub.into_iter().next() {
                                if count_s.eq_ignore_ascii_case("auto-fill") {
                                    out.push(GridTrack::AutoFill(Box::new(first)));
                                } else {
                                    out.push(GridTrack::AutoFit(Box::new(first)));
                                }
                            }
                        } else if let Ok(n) = count_s.parse::<usize>() {
                            let reps = n.min(64);
                            if reps > 0 {
                                let start = out.len();
                                let name_start = line_names.len();
                                parse_grid_tracks_into(
                                    parts[1].trim(),
                                    em,
                                    rem,
                                    vw,
                                    vh,
                                    depth + 1,
                                    out,
                                    line_names,
                                );
                                let unit_len = out.len() - start;
                                let unit_names = line_names.len() - name_start;
                                if unit_len > 0 {
                                    for rep in 1..reps {
                                        if out.len() >= MAX_GRID_TRACKS {
                                            break;
                                        }
                                        let take = unit_len.min(MAX_GRID_TRACKS - out.len());
                                        for idx in start..start + take {
                                            let item = out[idx].clone();
                                            out.push(item);
                                        }
                                        let line_shift = rep * unit_len;
                                        for nidx in name_start..name_start + unit_names {
                                            if line_names.len() >= MAX_GRID_LINE_NAMES {
                                                break;
                                            }
                                            let shifted = line_names[nidx].1 + line_shift;
                                            if shifted <= out.len() + 1 {
                                                let nm = line_names[nidx].0.clone();
                                                line_names.push((nm, shifted));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    out.push(parse_single_or_minmax_track(tok, em, rem, vw, vh));
                }
            }
        }
    }
}

fn parse_single_or_minmax_track(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> GridTrack {
    if let Some(inner) = strip_prefix_ascii_ci(tok, "minmax(").and_then(|r| r.strip_suffix(')')) {
        let parts = split_top_level(inner, ',');
        if parts.len() == 2 {
            let lo = parse_single_track(&parts[0].trim().to_ascii_lowercase(), em, rem, vw, vh);
            let hi = parse_single_track(&parts[1].trim().to_ascii_lowercase(), em, rem, vw, vh);
            return GridTrack::MinMax(Box::new(lo), Box::new(hi));
        }
    }
    parse_single_track(&tok.to_ascii_lowercase(), em, rem, vw, vh)
}

fn parse_single_track(tok: &str, em: f32, rem: f32, vw: f32, vh: f32) -> GridTrack {
    match tok.trim() {
        "min-content" => return GridTrack::MinContent,
        "max-content" => return GridTrack::MaxContent,
        "auto" => return GridTrack::Auto,
        _ => {}
    }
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

fn tokenize_grid_area_row(row: &str) -> Vec<Option<&str>> {
    let mut cells = Vec::new();
    let b = row.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'.' {
            while i < b.len() && b[i] == b'.' {
                i += 1;
            }
            cells.push(None);
        } else {
            let start = i;
            while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'.' {
                i += 1;
            }
            cells.push(Some(&row[start..i]));
        }
        if cells.len() >= MAX_GRID_TRACKS {
            break;
        }
    }
    cells
}

fn build_grid_template_areas(
    rows: &[&str],
) -> Option<Vec<(String, usize, usize, usize, usize)>> {
    if rows.is_empty() {
        return None;
    }
    let mut col_count: Option<usize> = None;
    let mut bounds: Vec<(String, usize, usize, usize, usize, usize)> = Vec::new();
    for (r_idx, row_str) in rows.iter().enumerate() {
        let cells = tokenize_grid_area_row(row_str);
        if cells.is_empty() {
            return None;
        }
        match col_count {
            None => col_count = Some(cells.len()),
            Some(expected) if expected != cells.len() => return None,
            _ => {}
        }
        let r1 = r_idx + 1;
        for (c_idx, cell) in cells.into_iter().enumerate() {
            let Some(name) = cell else { continue };
            let c1 = c_idx + 1;
            if let Some(entry) = bounds.iter_mut().find(|e| e.0.as_str() == name) {
                entry.1 = entry.1.min(c1);
                entry.2 = entry.2.max(c1);
                entry.3 = entry.3.min(r1);
                entry.4 = entry.4.max(r1);
                entry.5 += 1;
            } else {
                bounds.push((name.to_string(), c1, c1, r1, r1, 1));
            }
        }
    }
    let mut out = Vec::with_capacity(bounds.len());
    for (name, min_c, max_c, min_r, max_r, count) in bounds {
        let rect_cells = (max_c - min_c + 1).saturating_mul(max_r - min_r + 1);
        if rect_cells != count {
            return None;
        }
        out.push((name, min_c, max_c + 1, min_r, max_r + 1));
    }
    Some(out)
}

fn parse_grid_template_areas(v: &str) -> Option<Vec<(String, usize, usize, usize, usize)>> {
    let t = v.trim();
    if t.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let mut rows: Vec<&str> = Vec::new();
    let b = t.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let q = b[i];
        if q != b'"' && q != b'\'' {
            return None;
        }
        i += 1;
        let start = i;
        while i < b.len() && b[i] != q {
            if b[i] == b'\\' {
                i = next_after_escape(t, i);
                continue;
            }
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        rows.push(&t[start..i]);
        i += 1;
        if rows.len() > MAX_GRID_TRACKS {
            return None;
        }
    }
    build_grid_template_areas(&rows)
}

enum GridTemplateTok<'a> {
    LineNames(&'a str),
    AreaRow(&'a str),
    Track(&'a str),
}

fn tokenize_grid_template_rows(s: &str) -> Option<Vec<GridTemplateTok<'_>>> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'[' {
            let start = i + 1;
            i += 1;
            while i < b.len() && b[i] != b']' {
                if b[i] == b'\\' {
                    i = next_after_escape(s, i);
                    continue;
                }
                i += 1;
            }
            if i >= b.len() {
                return None;
            }
            out.push(GridTemplateTok::LineNames(&s[start..i]));
            i += 1;
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            i += 1;
            let start = i;
            while i < b.len() && b[i] != q {
                if b[i] == b'\\' {
                    i = next_after_escape(s, i);
                    continue;
                }
                i += 1;
            }
            if i >= b.len() {
                return None;
            }
            out.push(GridTemplateTok::AreaRow(&s[start..i]));
            i += 1;
            continue;
        }
        let start = i;
        let mut parens = 0i32;
        let mut quote: Option<u8> = None;
        while i < b.len() {
            if b[i] == b'\\' {
                i = next_after_escape(s, i);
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
                b'"' | b'\'' if parens == 0 => break,
                b'"' | b'\'' => quote = Some(b[i]),
                b'(' => parens += 1,
                b')' => parens = (parens - 1).max(0),
                b'[' if parens == 0 => break,
                c if c.is_ascii_whitespace() && parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if i > start {
            out.push(GridTemplateTok::Track(&s[start..i]));
        }
    }
    Some(out)
}

fn apply_grid_template_shorthand(
    st: &mut ComputedStyle,
    v: &str,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) {
    let t = v.trim();
    if t.eq_ignore_ascii_case("none") {
        if let Some(r) = st.rare.as_deref_mut() {
            r.grid_template_cols.clear();
            r.grid_template_rows.clear();
            r.grid_col_line_names.clear();
            r.grid_row_line_names.clear();
            r.grid_template_areas.clear();
        }
        return;
    }
    let slash_parts = split_top_level(t, '/');
    if slash_parts.is_empty() || slash_parts.len() > 2 {
        return;
    }
    let left = slash_parts[0].trim();
    let right = slash_parts.get(1).map(|s| s.trim());
    let has_area_quote = left.as_bytes().iter().any(|&c| c == b'"' || c == b'\'');
    if !has_area_quote {
        let Some(cols_str) = right else { return };
        let (rows, row_names) = parse_grid_tracks_with_names(left, em, rem, vw, vh, 0);
        let (cols, col_names) = parse_grid_tracks_with_names(cols_str, em, rem, vw, vh, 0);
        let r = st.rare_mut();
        r.grid_template_rows = rows;
        r.grid_row_line_names = row_names;
        r.grid_template_cols = cols;
        r.grid_col_line_names = col_names;
        r.grid_template_areas.clear();
        return;
    }
    let Some(toks) = tokenize_grid_template_rows(left) else { return };
    let mut row_strs: Vec<&str> = Vec::new();
    let mut row_tracks: Vec<GridTrack> = Vec::new();
    let mut row_names: Vec<(String, usize)> = Vec::new();
    let mut idx = 0usize;
    while idx < toks.len() {
        match toks[idx] {
            GridTemplateTok::LineNames(raw) => {
                push_grid_line_names(raw, row_tracks.len() + 1, &mut row_names);
                idx += 1;
            }
            GridTemplateTok::AreaRow(row_s) => {
                if row_tracks.len() >= MAX_GRID_TRACKS {
                    return;
                }
                row_strs.push(row_s);
                idx += 1;
                if let Some(GridTemplateTok::Track(tr_tok)) = toks.get(idx) {
                    row_tracks.push(parse_single_or_minmax_track(tr_tok, em, rem, vw, vh));
                    idx += 1;
                } else {
                    row_tracks.push(GridTrack::Auto);
                }
            }
            GridTemplateTok::Track(_) => return,
        }
    }
    let Some(areas) = build_grid_template_areas(&row_strs) else { return };
    let (cols, col_names) = match right {
        Some(cols_str) => parse_grid_tracks_with_names(cols_str, em, rem, vw, vh, 0),
        None => (Vec::new(), Vec::new()),
    };
    let r = st.rare_mut();
    r.grid_template_rows = row_tracks;
    r.grid_row_line_names = row_names;
    r.grid_template_cols = cols;
    r.grid_col_line_names = col_names;
    r.grid_template_areas = areas;
}

fn parse_grid_placement(v: &str) -> GridPlacement {
    let parts: Vec<&str> = v.split('/').map(str::trim).collect();
    let start = parts.first().map_or(GridLine::Auto, |s| parse_grid_line(s));
    let end = match parts.get(1) {
        Some(p1) => parse_grid_line(p1),
        None => match &start {
            GridLine::Named(name, None) => GridLine::Named(name.clone(), None),
            _ => GridLine::Auto,
        },
    };
    GridPlacement { start, end }
}

fn parse_grid_area(v: &str) -> (GridPlacement, GridPlacement) {
    let parts: Vec<&str> = v.split('/').map(str::trim).collect();
    let r_start = parts.first().map_or(GridLine::Auto, |s| parse_grid_line(s));
    let c_start = match parts.get(1) {
        Some(s) => parse_grid_line(s),
        None => match &r_start {
            GridLine::Named(name, None) => GridLine::Named(name.clone(), None),
            _ => GridLine::Auto,
        },
    };
    let r_end = match parts.get(2) {
        Some(s) => parse_grid_line(s),
        None => match &r_start {
            GridLine::Named(name, None) => GridLine::Named(name.clone(), None),
            _ => GridLine::Auto,
        },
    };
    let c_end = match parts.get(3) {
        Some(s) => parse_grid_line(s),
        None => match &c_start {
            GridLine::Named(name, None) => GridLine::Named(name.clone(), None),
            _ => GridLine::Auto,
        },
    };
    (
        GridPlacement { start: r_start, end: r_end },
        GridPlacement { start: c_start, end: c_end },
    )
}

fn is_valid_grid_line_ident(s: &str) -> bool {
    !s.is_empty() && !s.eq_ignore_ascii_case("auto") && !s.eq_ignore_ascii_case("span")
}

fn parse_grid_line(s: &str) -> GridLine {
    let toks: Vec<&str> = s.split_ascii_whitespace().collect();
    match toks.as_slice() {
        [t0] => {
            if t0.eq_ignore_ascii_case("auto") || t0.eq_ignore_ascii_case("span") {
                GridLine::Auto
            } else if let Ok(n) = t0.parse::<i32>() {
                if n != 0 { GridLine::Line(n) } else { GridLine::Auto }
            } else {
                GridLine::Named((*t0).to_string(), None)
            }
        }
        [t0, t1] => {
            if t0.eq_ignore_ascii_case("span") {
                if let Ok(n) = t1.parse::<i32>() {
                    if n > 0 { GridLine::Span(n as u32, None) } else { GridLine::Auto }
                } else if is_valid_grid_line_ident(t1) {
                    GridLine::Span(1, Some((*t1).to_string()))
                } else {
                    GridLine::Auto
                }
            } else if t1.eq_ignore_ascii_case("span") {
                if let Ok(n) = t0.parse::<i32>() {
                    if n > 0 { GridLine::Span(n as u32, None) } else { GridLine::Auto }
                } else if is_valid_grid_line_ident(t0) {
                    GridLine::Span(1, Some((*t0).to_string()))
                } else {
                    GridLine::Auto
                }
            } else if let Ok(n) = t0.parse::<i32>() {
                if n != 0 && is_valid_grid_line_ident(t1) {
                    GridLine::Named((*t1).to_string(), Some(n))
                } else {
                    GridLine::Auto
                }
            } else if let Ok(n) = t1.parse::<i32>() {
                if n != 0 && is_valid_grid_line_ident(t0) {
                    GridLine::Named((*t0).to_string(), Some(n))
                } else {
                    GridLine::Auto
                }
            } else {
                GridLine::Auto
            }
        }
        [t0, t1, t2] => {
            let mut has_span = false;
            let mut num: Option<u32> = None;
            let mut ident: Option<&str> = None;
            for t in [*t0, *t1, *t2] {
                if t.eq_ignore_ascii_case("span") && !has_span {
                    has_span = true;
                } else if let Ok(n) = t.parse::<i32>() {
                    if n > 0 && num.is_none() {
                        num = Some(n as u32);
                    } else {
                        return GridLine::Auto;
                    }
                } else if is_valid_grid_line_ident(t) && ident.is_none() {
                    ident = Some(t);
                } else {
                    return GridLine::Auto;
                }
            }
            match (has_span, num, ident) {
                (true, Some(n), Some(nm)) => GridLine::Span(n, Some(nm.to_string())),
                _ => GridLine::Auto,
            }
        }
        _ => GridLine::Auto,
    }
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

#[inline]
fn css_len_is_non_negative(l: CssLen) -> bool {
    match l {
        CssLen::Px(v)
        | CssLen::Em(v)
        | CssLen::Rem(v)
        | CssLen::Ch(v)
        | CssLen::Ex(v)
        | CssLen::Vw(v)
        | CssLen::Vh(v)
        | CssLen::Vmin(v)
        | CssLen::Vmax(v)
        | CssLen::Cqw(v)
        | CssLen::Cqh(v)
        | CssLen::Cqmin(v)
        | CssLen::Cqmax(v) => v >= 0.0,
    }
}

fn parse_line_clamp(v: &str, allow_trailing_str: bool) -> Option<u16> {
    let t = v.trim();
    if t.eq_ignore_ascii_case("none") {
        return Some(0);
    }
    let first = if allow_trailing_str {
        split_ws_top_level(t).into_iter().next()?
    } else {
        t
    };
    let n = first.parse::<u32>().ok()?;
    if n == 0 {
        return None;
    }
    Some(n.min(u16::MAX as u32) as u16)
}

fn parse_filter_amount(arg: &str, default: f32, clamp_unit: bool) -> Option<f32> {
    let t = arg.trim();
    let val = if t.is_empty() {
        default
    } else if let Some(pct) = t.strip_suffix('%') {
        pct.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0)? / 100.0
    } else {
        t.parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0)?
    };
    Some(if clamp_unit { val.clamp(0.0, 1.0) } else { val })
}

#[allow(clippy::too_many_arguments)]
fn parse_filter(
    v: &str,
    current: Color,
    dark: bool,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) -> Option<Vec<FilterOp>> {
    let vl = v.trim();
    if vl.is_empty() {
        return None;
    }
    if vl.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let mut ops = Vec::new();
    let mut rest = vl;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let open = rest.find('(')?;
        let name = rest[..open].trim().to_ascii_lowercase();
        let after = &rest[open + 1..];
        let close = find_matching_paren(after)?;
        let inner = after[..close].trim();
        rest = &after[close + 1..];
        let op = match name.as_str() {
            "blur" => {
                let px = if inner.is_empty() {
                    0.0
                } else {
                    parse_len(inner, em, rem, vw, vh).filter(|&x| x >= 0.0)?
                };
                FilterOp::Blur(px)
            }
            "brightness" => FilterOp::Brightness(parse_filter_amount(inner, 1.0, false)?),
            "contrast" => FilterOp::Contrast(parse_filter_amount(inner, 1.0, false)?),
            "grayscale" => FilterOp::Grayscale(parse_filter_amount(inner, 1.0, true)?),
            "invert" => FilterOp::Invert(parse_filter_amount(inner, 1.0, true)?),
            "opacity" => FilterOp::Opacity(parse_filter_amount(inner, 1.0, true)?),
            "saturate" => FilterOp::Saturate(parse_filter_amount(inner, 1.0, false)?),
            "sepia" => FilterOp::Sepia(parse_filter_amount(inner, 1.0, true)?),
            "hue-rotate" => {
                let rad = if inner.is_empty() {
                    0.0
                } else {
                    parse_angle(inner)?
                };
                FilterOp::HueRotate(rad)
            }
            "drop-shadow" => {
                let mut lengths = Vec::new();
                let mut color = None;
                for tok in split_ws_top_level(inner) {
                    if let Some(px) = parse_len(tok, em, rem, vw, vh) {
                        lengths.push(px);
                    } else if color.is_none() {
                        if let Some(c) = parse_color_with_current(tok, current, dark) {
                            color = Some(c);
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                if !(2..=3).contains(&lengths.len()) {
                    return None;
                }
                let blur = lengths.get(2).copied().unwrap_or(0.0);
                if blur < 0.0 {
                    return None;
                }
                FilterOp::DropShadow {
                    dx: lengths[0],
                    dy: lengths[1],
                    blur,
                    color: color.unwrap_or(current),
                }
            }
            _ => return None,
        };
        ops.push(op);
    }
    (!ops.is_empty()).then_some(ops)
}

fn parse_border(
    v: &str,
    current: Color,
    dark: bool,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) -> (f32, Option<Color>) {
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
                } else if let Some(c) = parse_color_with_current(tok, current, dark) {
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

fn parse_padding_val(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<(f32, f32)> {
    let t = v.trim();
    if t.is_empty() {
        return None;
    }
    if !t.as_bytes().contains(&b'(') {
        if let Some(p) = t.strip_suffix('%') {
            let n = p.trim().parse::<f32>().ok()?;
            return n.is_finite().then_some((0.0, n.max(0.0)));
        }
    }
    parse_len(t, em, rem, vw, vh).map(|px| (px.max(0.0), 0.0))
}

fn parse_padding_shorthand(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<(Edges, Edges)> {
    let toks = split_ws_top_level(v);
    if toks.is_empty() || toks.len() > 4 {
        return None;
    }
    let mut vals = [(0.0f32, 0.0f32); 4];
    for (i, tok) in toks.iter().enumerate() {
        vals[i] = parse_padding_val(tok, em, rem, vw, vh)?;
    }
    let [t, r, b, l] = match toks.len() {
        1 => [vals[0], vals[0], vals[0], vals[0]],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        4 => vals,
        _ => return None,
    };
    Some((
        Edges { top: t.0, right: r.0, bottom: b.0, left: l.0 },
        Edges { top: t.1, right: r.1, bottom: b.1, left: l.1 },
    ))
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
            if let Some(r) = st.rare.as_deref_mut() {
                r.flex_basis_calc = None;
            }
            return;
        }
        "auto" => {
            st.flex_grow = 1.0;
            st.flex_shrink = 1.0;
            st.flex_basis = SizeVal::Auto;
            if let Some(r) = st.rare.as_deref_mut() {
                r.flex_basis_calc = None;
            }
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
            if let Some(r) = st.rare.as_deref_mut() {
                r.flex_basis_calc = None;
            }
        } else {
            let (sz, calc) = parse_size_and_calc(bt, em, rem, vw, vh);
            st.flex_basis = sz;
            set_rare_calc!(st, flex_basis_calc, calc);
        }
    } else {
        st.flex_basis = SizeVal::Px(0.0);
        if let Some(r) = st.rare.as_deref_mut() {
            r.flex_basis_calc = None;
        }
    }
}

struct ParsedFontShorthand {
    italic: bool,
    weight: u16,
    size: f32,
    line_height: f32,
    families: Arc<[String]>,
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
            if b[i] == b'\\' {
                i = next_after_escape(src, i);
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
        families: Arc::from(families),
    })
}

fn parse_mask_image_value(v: &str, is_shorthand: bool) -> Option<(bool, Option<String>)> {
    let mut saw_none = false;
    let mut saw_gradient = false;
    let mut saw_other_valid = false;
    for layer in split_top_level(v, ',') {
        let toks = if is_shorthand {
            split_bg_tokens(layer)
        } else {
            split_ws_top_level(layer)
        };
        for tok in toks {
            if let Some(inner) = strip_css_fn(tok, "url(") {
                let url = unquote(inner.trim()).trim().to_string();
                if !url.is_empty() {
                    return Some((true, Some(url)));
                }
            }
            let tl = tok.to_ascii_lowercase();
            if tl == "none" {
                saw_none = true;
            } else if strip_css_fn(tok, "linear-gradient(").is_some()
                || strip_css_fn(tok, "radial-gradient(").is_some()
                || strip_css_fn(tok, "conic-gradient(").is_some()
            {
                saw_gradient = true;
            } else if is_shorthand
                && matches!(
                    tl.as_str(),
                    "no-repeat"
                        | "repeat"
                        | "repeat-x"
                        | "repeat-y"
                        | "space"
                        | "round"
                        | "center"
                        | "top"
                        | "bottom"
                        | "left"
                        | "right"
                        | "cover"
                        | "contain"
                        | "auto"
                        | "alpha"
                        | "luminance"
                        | "match-source"
                        | "border-box"
                        | "padding-box"
                        | "content-box"
                        | "fill-box"
                        | "stroke-box"
                        | "view-box"
                        | "no-clip"
                        | "add"
                        | "subtract"
                        | "intersect"
                        | "exclude"
                )
            {
                saw_other_valid = true;
            }
        }
    }
    if saw_gradient {
        Some((true, None))
    } else if saw_none || saw_other_valid {
        Some((false, None))
    } else {
        None
    }
}

fn parse_background_image(v: &str, current: Color, dark: bool) -> Option<BackgroundImage> {
    for layer in split_top_level(v, ',') {
        for tok in split_ws_top_level(layer) {
            if let Some(img) = parse_background_image_token(tok, current, dark) {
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

fn parse_background_image_token(tok: &str, current: Color, dark: bool) -> Option<BackgroundImage> {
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
        let stops = parse_gradient_stops(&args[start..], current, dark);
        return (!stops.is_empty()).then_some(BackgroundImage::LinearGradient { angle_deg, stops });
    }
    if let Some(inner) = strip_css_fn(tok, "radial-gradient(") {
        let args: Vec<&str> = split_top_level(inner, ',').into_iter().map(str::trim).collect();
        if args.is_empty() {
            return None;
        }
        let first_tok = split_ws_top_level(args[0]).into_iter().next().unwrap_or("");
        let start = if parse_color_with_current(first_tok, current, dark).is_none() { 1 } else { 0 };
        let stops = parse_gradient_stops(&args[start..], current, dark);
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

fn parse_gradient_stops(args: &[&str], current: Color, dark: bool) -> Vec<GradientStop> {
    let mut stops = Vec::with_capacity(args.len());
    for arg in args {
        let toks = split_ws_top_level(arg);
        let Some(first) = toks.first() else { continue };
        let Some(color) = parse_color_with_current(first, current, dark) else { continue };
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

#[allow(clippy::too_many_arguments)]
fn parse_box_shadows(
    v: &str,
    current: Color,
    dark: bool,
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
) -> Vec<BoxShadow> {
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
            } else if let Some(c) = parse_color_with_current(tok, current, dark) {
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
    let raw = v.trim();
    if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("normal") {
        return None;
    }
    // CSS Content Level 3 §2: strip optional `/ <alt-text>` suffix outside quotes.
    let mut main_part = raw;
    {
        let bytes = raw.as_bytes();
        let mut i = 0;
        let mut quote: u8 = 0;
        let mut depth: usize = 0;
        while i < bytes.len() {
            let c = bytes[i];
            if quote != 0 {
                if c == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'(' {
                depth += 1;
            } else if c == b')' {
                depth = depth.saturating_sub(1);
            } else if c == b'/' && depth == 0 {
                main_part = raw[..i].trim();
                break;
            }
            i += 1;
        }
    }
    if main_part.is_empty()
        || main_part.eq_ignore_ascii_case("none")
        || main_part.eq_ignore_ascii_case("normal")
    {
        return None;
    }
    let mut out = String::new();
    let mut found_string = false;
    let mut chars = main_part.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' || ch == '\'' {
            let q = ch;
            found_string = true;
            while let Some(c) = chars.next() {
                if c == q {
                    break;
                }
                if c != '\\' {
                    out.push(c);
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
        }
    }
    if found_string {
        Some(out)
    } else {
        None
    }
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
            "ch" | "ex" => (num * 0.5 * self.em, None),
            "pt" => (num * 96.0 / 72.0, None),
            "vw" | "dvw" | "svw" | "lvw" => (num * self.vw / 100.0, None),
            "vh" | "dvh" | "svh" | "lvh" => (num * self.vh / 100.0, None),
            "cqw" | "cqi" => (num * active_cq_width(self.vw) / 100.0, None),
            "cqh" | "cqb" => (num * active_cq_height(self.vh) / 100.0, None),
            "cqmin" => (
                num * active_cq_width(self.vw).min(active_cq_height(self.vh)) / 100.0,
                None,
            ),
            "cqmax" => (
                num * active_cq_width(self.vw).max(active_cq_height(self.vh)) / 100.0,
                None,
            ),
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
    } else if let Some(n) = t.strip_suffix("ch").or_else(|| t.strip_suffix("ex")) {
        n.trim().parse::<f32>().ok().map(|v| v * 0.5 * em)
    } else if let Some(n) = t.strip_suffix("pt") {
        n.trim().parse::<f32>().ok().map(|v| v * 96.0 / 72.0)
    } else if let Some(n) = t
        .strip_suffix("dvw")
        .or_else(|| t.strip_suffix("svw"))
        .or_else(|| t.strip_suffix("lvw"))
    {
        n.trim().parse::<f32>().ok().map(|v| v * vw / 100.0)
    } else if let Some(n) = t.strip_suffix("cqmin") {
        n.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * active_cq_width(vw).min(active_cq_height(vh)) / 100.0)
    } else if let Some(n) = t.strip_suffix("cqmax") {
        n.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * active_cq_width(vw).max(active_cq_height(vh)) / 100.0)
    } else if let Some(n) = t.strip_suffix("cqw").or_else(|| t.strip_suffix("cqi")) {
        n.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * active_cq_width(vw) / 100.0)
    } else if let Some(n) = t
        .strip_suffix("dvh")
        .or_else(|| t.strip_suffix("svh"))
        .or_else(|| t.strip_suffix("lvh"))
    {
        n.trim().parse::<f32>().ok().map(|v| v * vh / 100.0)
    } else if let Some(n) = t.strip_suffix("cqh").or_else(|| t.strip_suffix("cqb")) {
        n.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * active_cq_height(vh) / 100.0)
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

fn parse_color_with_current(s: &str, current: Color, dark: bool) -> Option<Color> {
    parse_color_ctx(s, Some(current), dark, 0)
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

fn parse_alpha_token(tok: &str) -> Option<u8> {
    let t = tok.trim();
    if t.eq_ignore_ascii_case("none") {
        return Some(0);
    }
    if let Some(pct) = t.strip_suffix('%') {
        Some(
            (pct.trim()
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())?
                .clamp(0.0, 100.0)
                * 2.55)
                .round() as u8,
        )
    } else {
        Some(
            (t.parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())?
                .clamp(0.0, 1.0)
                * 255.0)
                .round() as u8,
        )
    }
}

fn split_color_slash(inner: &str) -> Option<(&str, Option<&str>)> {
    if let Some((ch, alpha)) = inner.split_once('/') {
        if alpha.contains('/') {
            return None;
        }
        Some((ch.trim(), Some(alpha.trim())))
    } else {
        Some((inner.trim(), None))
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_linear(u: u8) -> f32 {
    let c = u as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn oklab_to_srgb(l: f32, a: f32, b: f32) -> (u8, u8, u8) {
    let l_ = l + 0.3963377774 * a + 0.2158037573 * b;
    let m_ = l - 0.1055613458 * a - 0.0638541728 * b;
    let s_ = l - 0.0894841775 * a - 1.2914855480 * b;
    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;
    let lr = 4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3;
    let lg = -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3;
    let lb = -0.0041960863 * l3 - 0.7034186147 * m3 + 1.7076147010 * s3;
    (
        (linear_to_srgb(lr) * 255.0).round() as u8,
        (linear_to_srgb(lg) * 255.0).round() as u8,
        (linear_to_srgb(lb) * 255.0).round() as u8,
    )
}

fn srgb_to_oklab(col: Color) -> (f32, f32, f32) {
    let r = srgb_to_linear(col.r);
    let g = srgb_to_linear(col.g);
    let b = srgb_to_linear(col.b);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    (
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    )
}

fn parse_oklab_fn(inner: &str) -> Option<Color> {
    let (ch, alpha_opt) = split_color_slash(inner)?;
    let parts: Vec<&str> = ch.split_whitespace().collect();
    if parts.len() != 3 {
        return None;
    }
    let l = if parts[0] == "none" {
        0.0
    } else if let Some(pct) = parts[0].strip_suffix('%') {
        (pct.parse::<f32>().ok().filter(|v| v.is_finite())? / 100.0).clamp(0.0, 1.0)
    } else {
        parts[0].parse::<f32>().ok().filter(|v| v.is_finite())?.clamp(0.0, 1.0)
    };
    let parse_ab = |tok: &str| -> Option<f32> {
        if tok == "none" {
            Some(0.0)
        } else if let Some(pct) = tok.strip_suffix('%') {
            Some(pct.parse::<f32>().ok().filter(|v| v.is_finite())? * 0.004)
        } else {
            tok.parse::<f32>().ok().filter(|v| v.is_finite())
        }
    };
    let a = parse_ab(parts[1])?;
    let b = parse_ab(parts[2])?;
    let alpha = match alpha_opt {
        Some(ap) => parse_alpha_token(ap)?,
        None => 255,
    };
    let (r, g, b_u8) = oklab_to_srgb(l, a, b);
    Some(Color { r, g, b: b_u8, a: alpha })
}

fn parse_oklch_fn(inner: &str) -> Option<Color> {
    let (ch, alpha_opt) = split_color_slash(inner)?;
    let parts: Vec<&str> = ch.split_whitespace().collect();
    if parts.len() != 3 {
        return None;
    }
    let l = if parts[0] == "none" {
        0.0
    } else if let Some(pct) = parts[0].strip_suffix('%') {
        (pct.parse::<f32>().ok().filter(|v| v.is_finite())? / 100.0).clamp(0.0, 1.0)
    } else {
        parts[0].parse::<f32>().ok().filter(|v| v.is_finite())?.clamp(0.0, 1.0)
    };
    let c = if parts[1] == "none" {
        0.0
    } else if let Some(pct) = parts[1].strip_suffix('%') {
        (pct.parse::<f32>().ok().filter(|v| v.is_finite())? * 0.004).max(0.0)
    } else {
        parts[1].parse::<f32>().ok().filter(|v| v.is_finite())?.max(0.0)
    };
    let h = if parts[2] == "none" {
        0.0
    } else {
        parse_hue_deg(parts[2])?
    };
    let alpha = match alpha_opt {
        Some(ap) => parse_alpha_token(ap)?,
        None => 255,
    };
    let rad = h.to_radians();
    let (r, g, b_u8) = oklab_to_srgb(l, c * rad.cos(), c * rad.sin());
    Some(Color { r, g, b: b_u8, a: alpha })
}

fn interp_hue_deg(h1: f32, h2: f32, t: f32, method: &str) -> f32 {
    let mut a = h1.rem_euclid(360.0);
    let mut b = h2.rem_euclid(360.0);
    let diff = b - a;
    match method {
        "longer" => {
            if diff > 0.0 && diff < 180.0 {
                a += 360.0;
            } else if diff > -180.0 && diff <= 0.0 {
                b += 360.0;
            }
        }
        "increasing" => {
            if b < a {
                b += 360.0;
            }
        }
        "decreasing" => {
            if a < b {
                a += 360.0;
            }
        }
        _ => {
            if diff > 180.0 {
                a += 360.0;
            } else if diff < -180.0 {
                b += 360.0;
            }
        }
    }
    (a + (b - a) * t).rem_euclid(360.0)
}

fn parse_color_mix_arg(
    part: &str,
    current: Option<Color>,
    dark: bool,
    depth: usize,
) -> Option<(Color, Option<f32>)> {
    let toks = split_ws_top_level(part.trim());
    let parse_pct = |tok: &str| -> Option<f32> {
        let p = tok.strip_suffix('%')?.trim().parse::<f32>().ok()?;
        (p.is_finite() && (0.0..=100.0).contains(&p)).then_some(p / 100.0)
    };
    match toks.as_slice() {
        [c] => Some((parse_color_ctx(c, current, dark, depth + 1)?, None)),
        [a, b] => {
            if let Some(p) = parse_pct(b) {
                Some((parse_color_ctx(a, current, dark, depth + 1)?, Some(p)))
            } else if let Some(p) = parse_pct(a) {
                Some((parse_color_ctx(b, current, dark, depth + 1)?, Some(p)))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_color_mix_fn(
    inner: &str,
    current: Option<Color>,
    dark: bool,
    depth: usize,
) -> Option<Color> {
    if depth >= 16 {
        return None;
    }
    let parts = split_top_level(inner, ',');
    if parts.len() != 3 {
        return None;
    }
    let method_toks: Vec<&str> = parts[0].split_whitespace().collect();
    if method_toks.len() < 2 || !method_toks[0].eq_ignore_ascii_case("in") {
        return None;
    }
    let space = method_toks[1].to_ascii_lowercase();
    if !matches!(
        space.as_str(),
        "srgb" | "srgb-linear" | "oklab" | "oklch" | "lab" | "lch" | "hsl" | "hwb"
    ) {
        return None;
    }
    let hue_method = method_toks.get(2).copied().unwrap_or("shorter");
    let (c1, p1_opt) = parse_color_mix_arg(parts[1], current, dark, depth)?;
    let (c2, p2_opt) = parse_color_mix_arg(parts[2], current, dark, depth)?;
    let (p1, p2, alpha_mult) = match (p1_opt, p2_opt) {
        (None, None) => (0.5f32, 0.5f32, 1.0f32),
        (Some(a), None) => (a, 1.0 - a, 1.0),
        (None, Some(b)) => (1.0 - b, b, 1.0),
        (Some(a), Some(b)) => {
            let sum = a + b;
            if sum <= 0.0 {
                return None;
            }
            (a / sum, b / sum, sum.min(1.0))
        }
    };
    let a1 = c1.a as f32 / 255.0;
    let a2 = c2.a as f32 / 255.0;
    let out_a = (p1 * a1 + p2 * a2).clamp(0.0, 1.0);
    if out_a <= 1e-6 {
        return Some(Color::TRANSPARENT);
    }
    let w1 = (p1 * a1) / out_a;
    let w2 = (p2 * a2) / out_a;
    let final_a = ((out_a * alpha_mult).clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b) = match space.as_str() {
        "srgb-linear" => {
            let lr = w1 * srgb_to_linear(c1.r) + w2 * srgb_to_linear(c2.r);
            let lg = w1 * srgb_to_linear(c1.g) + w2 * srgb_to_linear(c2.g);
            let lb = w1 * srgb_to_linear(c1.b) + w2 * srgb_to_linear(c2.b);
            (
                (linear_to_srgb(lr) * 255.0).round() as u8,
                (linear_to_srgb(lg) * 255.0).round() as u8,
                (linear_to_srgb(lb) * 255.0).round() as u8,
            )
        }
        "oklab" | "lab" => {
            let (l1, a1_, b1_) = srgb_to_oklab(c1);
            let (l2, a2_, b2_) = srgb_to_oklab(c2);
            oklab_to_srgb(w1 * l1 + w2 * l2, w1 * a1_ + w2 * a2_, w1 * b1_ + w2 * b2_)
        }
        "oklch" | "lch" => {
            let (l1, a1_, b1_) = srgb_to_oklab(c1);
            let (l2, a2_, b2_) = srgb_to_oklab(c2);
            let ch1 = a1_.hypot(b1_);
            let ch2 = a2_.hypot(b2_);
            let h1 = b1_.atan2(a1_).to_degrees().rem_euclid(360.0);
            let h2 = b2_.atan2(a2_).to_degrees().rem_euclid(360.0);
            let h = if ch1 < 1e-4 && ch2 < 1e-4 {
                0.0
            } else if ch1 < 1e-4 {
                h2
            } else if ch2 < 1e-4 {
                h1
            } else {
                interp_hue_deg(h1, h2, w2, hue_method)
            };
            let l = w1 * l1 + w2 * l2;
            let ch = w1 * ch1 + w2 * ch2;
            let rad = h.to_radians();
            oklab_to_srgb(l, ch * rad.cos(), ch * rad.sin())
        }
        _ => (
            (w1 * c1.r as f32 + w2 * c2.r as f32).clamp(0.0, 255.0).round() as u8,
            (w1 * c1.g as f32 + w2 * c2.g as f32).clamp(0.0, 255.0).round() as u8,
            (w1 * c1.b as f32 + w2 * c2.b as f32).clamp(0.0, 255.0).round() as u8,
        ),
    };
    Some(Color { r, g, b, a: final_a })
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
    parse_color_ctx(s, None, false, 0)
}

fn parse_color_ctx(s: &str, current: Option<Color>, dark: bool, depth: usize) -> Option<Color> {
    if depth >= 16 {
        return None;
    }
    let t = s.trim().to_ascii_lowercase();
    if t == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    if t == "currentcolor" {
        return current;
    }
    if let Some(inner) = strip_css_fn(&t, "light-dark(") {
        let parts = split_top_level(inner, ',');
        if parts.len() != 2 {
            return None;
        }
        let light = parse_color_ctx(parts[0], current, dark, depth + 1)?;
        let dark_c = parse_color_ctx(parts[1], current, dark, depth + 1)?;
        return Some(if dark { dark_c } else { light });
    }
    if let Some(inner) = strip_css_fn(&t, "color-mix(") {
        return parse_color_mix_fn(inner, current, dark, depth);
    }
    if let Some(inner) = strip_css_fn(&t, "oklch(") {
        return parse_oklch_fn(inner);
    }
    if let Some(inner) = strip_css_fn(&t, "oklab(") {
        return parse_oklab_fn(inner);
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
        "aliceblue" => 0xf0f8ff, "antiquewhite" => 0xfaebd7, "aqua" | "cyan" => 0x00ffff,
        "aquamarine" => 0x7fffd4, "azure" => 0xf0ffff, "beige" => 0xf5f5dc,
        "bisque" => 0xffe4c4, "black" => 0x000000, "blanchedalmond" => 0xffebcd,
        "blue" => 0x0000ff, "blueviolet" => 0x8a2be2, "brown" => 0xa52a2a,
        "burlywood" => 0xdeb887, "cadetblue" => 0x5f9ea0, "chartreuse" => 0x7fff00,
        "chocolate" => 0xd2691e, "coral" => 0xff7f50, "cornflowerblue" => 0x6495ed,
        "cornsilk" => 0xfff8dc, "crimson" => 0xdc143c, "darkblue" => 0x00008b,
        "darkcyan" => 0x008b8b, "darkgoldenrod" => 0xb8860b,
        "darkgray" | "darkgrey" => 0xa9a9a9, "darkgreen" => 0x006400,
        "darkkhaki" => 0xbdb76b, "darkmagenta" => 0x8b008b, "darkolivegreen" => 0x556b2f,
        "darkorange" => 0xff8c00, "darkorchid" => 0x9932cc, "darkred" => 0x8b0000,
        "darksalmon" => 0xe9967a, "darkseagreen" => 0x8fbc8f, "darkslateblue" => 0x483d8b,
        "darkslategray" | "darkslategrey" => 0x2f4f4f, "darkturquoise" => 0x00ced1,
        "darkviolet" => 0x9400d3, "deeppink" => 0xff1493, "deepskyblue" => 0x00bfff,
        "dimgray" | "dimgrey" => 0x696969, "dodgerblue" => 0x1e90ff,
        "firebrick" => 0xb22222, "floralwhite" => 0xfffaf0, "forestgreen" => 0x228b22,
        "fuchsia" | "magenta" => 0xff00ff, "gainsboro" => 0xdcdcdc,
        "ghostwhite" => 0xf8f8ff, "gold" => 0xffd700, "goldenrod" => 0xdaa520,
        "gray" | "grey" => 0x808080, "green" => 0x008000, "greenyellow" => 0xadff2f,
        "honeydew" => 0xf0fff0, "hotpink" => 0xff69b4, "indianred" => 0xcd5c5c,
        "indigo" => 0x4b0082, "ivory" => 0xfffff0, "khaki" => 0xf0e68c,
        "lavender" => 0xe6e6fa, "lavenderblush" => 0xfff0f5, "lawngreen" => 0x7cfc00,
        "lemonchiffon" => 0xfffacd, "lightblue" => 0xadd8e6, "lightcoral" => 0xf08080,
        "lightcyan" => 0xe0ffff, "lightgoldenrodyellow" => 0xfafad2,
        "lightgray" | "lightgrey" => 0xd3d3d3, "lightgreen" => 0x90ee90,
        "lightpink" => 0xffb6c1, "lightsalmon" => 0xffa07a, "lightseagreen" => 0x20b2aa,
        "lightskyblue" => 0x87cefa, "lightslategray" | "lightslategrey" => 0x778899,
        "lightsteelblue" => 0xb0c4de, "lightyellow" => 0xffffe0, "lime" => 0x00ff00,
        "limegreen" => 0x32cd32, "linen" => 0xfaf0e6, "maroon" => 0x800000,
        "mediumaquamarine" => 0x66cdaa, "mediumblue" => 0x0000cd,
        "mediumorchid" => 0xba55d3, "mediumpurple" => 0x9370db,
        "mediumseagreen" => 0x3cb371, "mediumslateblue" => 0x7b68ee,
        "mediumspringgreen" => 0x00fa9a, "mediumturquoise" => 0x48d1cc,
        "mediumvioletred" => 0xc71585, "midnightblue" => 0x191970,
        "mintcream" => 0xf5fffa, "mistyrose" => 0xffe4e1, "moccasin" => 0xffe4b5,
        "navajowhite" => 0xffdead, "navy" => 0x000080, "oldlace" => 0xfdf5e6,
        "olive" => 0x808000, "olivedrab" => 0x6b8e23, "orange" => 0xffa500,
        "orangered" => 0xff4500, "orchid" => 0xda70d6, "palegoldenrod" => 0xeee8aa,
        "palegreen" => 0x98fb98, "paleturquoise" => 0xafeeee,
        "palevioletred" => 0xdb7093, "papayawhip" => 0xffefd5, "peachpuff" => 0xffdab9,
        "peru" => 0xcd853f, "pink" => 0xffc0cb, "plum" => 0xdda0dd,
        "powderblue" => 0xb0e0e6, "purple" => 0x800080, "rebeccapurple" => 0x663399,
        "red" => 0xff0000, "rosybrown" => 0xbc8f8f, "royalblue" => 0x4169e1,
        "saddlebrown" => 0x8b4513, "salmon" => 0xfa8072, "sandybrown" => 0xf4a460,
        "seagreen" => 0x2e8b57, "seashell" => 0xfff5ee, "sienna" => 0xa0522d,
        "silver" => 0xc0c0c0, "skyblue" => 0x87ceeb, "slateblue" => 0x6a5acd,
        "slategray" | "slategrey" => 0x708090, "snow" => 0xfffafa,
        "springgreen" => 0x00ff7f, "steelblue" => 0x4682b4, "tan" => 0xd2b48c,
        "teal" => 0x008080, "thistle" => 0xd8bfd8, "tomato" => 0xff6347,
        "turquoise" => 0x40e0d0, "violet" => 0xee82ee, "wheat" => 0xf5deb3,
        "white" => 0xffffff, "whitesmoke" => 0xf5f5f5, "yellow" => 0xffff00,
        "yellowgreen" => 0x9acd32,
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
        assert_eq!(styles[grid.0].grid_template_cols().len(), 4);
        assert_eq!(styles[grid.0].row_gap, 8.0);
        assert_eq!(styles[grid.0].col_gap, 16.0);

        let span = doc.query_selector(doc.root, "span").unwrap();
        assert_eq!(styles[span.0].font_family.as_ref(), ["MyWebFont", "sans-serif"]);
        let card = doc.query_selector(doc.root, ".card").unwrap();
        assert_eq!(styles[card.0].position, Position::Absolute);
        assert_eq!(styles[card.0].top, SizeVal::Px(10.0));
        assert_eq!(styles[card.0].right, SizeVal::Px(20.0));
        assert_eq!(styles[card.0].z_index, Some(5));
        assert_eq!(styles[card.0].transform().len(), 2);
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
            *lin.background_image(),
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
            *rad.background_image(),
            BackgroundImage::RadialGradient {
                stops: vec![
                    GradientStop { color: Color::WHITE, pos: Some(0.0) },
                    GradientStop { color: Color::BLACK, pos: Some(1.0) },
                ],
            }
        );

        let u = &styles[doc.get_element_by_id("u").unwrap().0];
        assert_eq!(u.background, Color { r: 0x11, g: 0x22, b: 0x33, a: 255 });
        assert_eq!(*u.background_image(), BackgroundImage::Url("https://example.com/bg.png".into()));

        let dir = &styles[doc.get_element_by_id("dir").unwrap().0];
        assert_eq!(
            *dir.background_image(),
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
        assert_eq!(card.box_shadows().len(), 2);
        assert_eq!(
            card.box_shadows()[0],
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
            card.box_shadows()[1],
            BoxShadow {
                offset_x: 1.0,
                offset_y: 2.0,
                blur: 3.0,
                spread: 4.0,
                color: Color { r: 255, g: 0, b: 0, a: 255 },
                inset: true,
            }
        );
        assert_eq!(card.width_calc().unwrap().eval(1000.0), 760.0);
        assert_eq!(card.max_width_calc().unwrap().eval(800.0), 600.0);
        assert_eq!(card.max_width_calc().unwrap().eval(400.0), 400.0);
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
        assert_eq!(styles[host.0].content(), None);

        let pseudos = compute_pseudo_styles(&doc, &sheets, false, 800.0, 600.0, None, None, &styles);
        let before = pseudos.before.get(&host).unwrap();
        assert_eq!(before.content(), Some("hi"));
        assert_eq!(before.color, Color { r: 255, g: 0, b: 0, a: 255 });

        let after = pseudos.after.get(&host).unwrap();
        assert_eq!(after.content(), Some(""));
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
        assert_eq!(c.background_size(), BgSize::Contain);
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
            *styles[doc.get_element_by_id("rel").unwrap().0].background_image(),
            BackgroundImage::Url("https://example.com/assets/img/a.svg".into())
        );
        assert_eq!(
            *styles[doc.get_element_by_id("short").unwrap().0].background_image(),
            BackgroundImage::Url("https://example.com/assets/img/b.png".into())
        );
        assert_eq!(
            *styles[doc.get_element_by_id("abs").unwrap().0].background_image(),
            BackgroundImage::Url("https://cdn.example/c.png".into())
        );
        assert_eq!(
            *styles[doc.get_element_by_id("data").unwrap().0].background_image(),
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
        assert_eq!(bold_sh.font_family.as_ref(), ["Inter", "sans-serif"]);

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
        assert_eq!(avatar.border_radii, [CssCornerRadius::Pct(50.0); 4]);

        let px_ov = &styles[doc.get_element_by_id("px-override").unwrap().0];
        assert_eq!(px_ov.border_radii, [CssCornerRadius::Px(12.0); 4]);

        let corner = &styles[doc.get_element_by_id("corner").unwrap().0];
        assert_eq!(
            corner.border_radii,
            [
                CssCornerRadius::Pct(25.0),
                CssCornerRadius::Px(0.0),
                CssCornerRadius::Px(0.0),
                CssCornerRadius::Px(0.0),
            ]
        );

        let p1 = &styles[doc.get_element_by_id("p1").unwrap().0];
        assert_eq!(p1.svg_fill(), Some("currentColor"));
        assert_eq!(p1.svg_stroke(), Some("#22c55e"));

        let p2 = &styles[doc.get_element_by_id("p2").unwrap().0];
        assert_eq!(p2.svg_fill(), Some("none"));
        assert_eq!(p2.svg_stroke(), Some("#ff0000"));

        let bg1 = &styles[doc.get_element_by_id("bg1").unwrap().0];
        assert_eq!(bg1.bg_pos_x(), BgPos::Pct(100.0));
        assert_eq!(bg1.bg_pos_y(), BgPos::Px(20.0));
        assert_eq!(bg1.background_size(), BgSize::Dims(SizeVal::Px(20.0), SizeVal::Px(40.0)));

        let bg2 = &styles[doc.get_element_by_id("bg2").unwrap().0];
        assert_eq!(bg2.bg_pos_x(), BgPos::Pct(50.0));
        assert_eq!(bg2.bg_pos_y(), BgPos::Pct(100.0));
        assert_eq!(bg2.background_size(), BgSize::Dims(SizeVal::Pct(50.0), SizeVal::Auto));

        let bg3 = &styles[doc.get_element_by_id("bg3").unwrap().0];
        assert_eq!(bg3.bg_pos_x(), BgPos::Pct(50.0));
        assert_eq!(bg3.bg_pos_y(), BgPos::Pct(0.0));
        assert_eq!(bg3.background_size(), BgSize::Dims(SizeVal::Pct(100.0), SizeVal::Pct(100.0)));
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
        assert_eq!(bad.grid_template_cols(), &[GridTrack::Auto, GridTrack::Auto]);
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
        let mut vars = CssVars::default();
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
            *styles[doc.get_element_by_id("sheet-bg").unwrap().0].background_image(),
            BackgroundImage::Url(data_url.clone())
        );
        assert_eq!(
            *styles[inline_bg.0].background_image(),
            BackgroundImage::Url(data_url)
        );
        let bl_lower_color = styles[doc.get_element_by_id("bl-lower").unwrap().0].color;
        assert_eq!(bl_lower_color, styles[body].color);
        assert_ne!(bl_lower_color, parse_color("#ff0000").unwrap());
        assert_eq!(
            *styles[doc.get_element_by_id("bl-upper").unwrap().0].background_image(),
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
            *styles[doc.get_element_by_id("nested-url").unwrap().0].background_image(),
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

        let mut vars = CssVars::default();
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

        let empty_vars = CssVars::default();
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

        match grad_styles[grad_doc.get_element_by_id("lin").unwrap().0].background_image() {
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
        match grad_styles[grad_doc.get_element_by_id("rad").unwrap().0].background_image() {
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
        match grad_styles[grad_doc.get_element_by_id("inf").unwrap().0].background_image() {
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
            grad_styles[grad_doc.get_element_by_id("tf").unwrap().0].transform(),
            &[TransformOp::Scale(1.0, 1.0)]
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
        let empty_vars = CssVars::default();
        assert_eq!(resolve_vars(&nested_closed, &empty_vars, 0), None);
        assert!(started.elapsed() < Duration::from_secs(5));

        assert_eq!(styles_amp[doc.get_element_by_id("u0").unwrap().0].font_size, 12.0);
        assert_eq!(styles_amp[doc.get_element_by_id("u199").unwrap().0].font_size, 12.0);
        assert_eq!(styles_long[doc.get_element_by_id("u0").unwrap().0].font_size, 12.0);
        assert_eq!(styles_nested[doc.get_element_by_id("u0").unwrap().0].font_size, 12.0);

        let mut vars = CssVars::default();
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

    #[test]
    fn wave2a_rule_index_cow_vars_and_modern_media_queries() {
        assert!(media_matches("(width>=1012px)", false, 1012.0, 800.0));
        assert!(!media_matches("(width>=1012px)", false, 1011.0, 800.0));
        assert!(media_matches("(width<=1011.98px)", false, 1011.0, 800.0));
        assert!(!media_matches("(width<=1011.98px)", false, 1012.0, 800.0));
        assert!(media_matches("(1012px <= width)", false, 1200.0, 800.0));
        assert!(media_matches("(63.25rem <= width < 80rem)", false, 1012.0, 800.0));
        assert!(media_matches("(63.25rem <= width < 80rem)", false, 1279.0, 800.0));
        assert!(!media_matches("(63.25rem <= width < 80rem)", false, 1280.0, 800.0));
        assert!(!media_matches("(63.25rem <= width < 80rem)", false, 1011.0, 800.0));
        assert!(media_matches("(63.25rem <= width <= 1279.98px)", false, 1279.5, 800.0));
        assert!(media_matches("(height >= 600px)", false, 1200.0, 600.0));
        assert!(!media_matches("(height > 600px)", false, 1200.0, 600.0));

        assert!(media_matches("not all and (prefers-color-scheme: dark)", false, 1200.0, 800.0));
        assert!(!media_matches("not all and (prefers-color-scheme: dark)", true, 1200.0, 800.0));
        assert!(media_matches("not (hover: none)", false, 1200.0, 800.0));
        assert!(!media_matches("not screen", false, 1200.0, 800.0));

        assert!(media_matches("(pointer: fine) and (any-pointer: fine)", false, 1200.0, 800.0));
        assert!(!media_matches("(pointer: coarse)", false, 1200.0, 800.0));
        assert!(media_matches("(hover: hover) and (any-hover: hover)", false, 1200.0, 800.0));
        assert!(!media_matches("(hover: none)", false, 1200.0, 800.0));
        assert!(media_matches("(forced-colors: none)", false, 1200.0, 800.0));
        assert!(!media_matches("(forced-colors: active)", false, 1200.0, 800.0));
        assert!(media_matches("(prefers-reduced-motion: no-preference)", false, 1200.0, 800.0));
        assert!(!media_matches("(prefers-reduced-motion: reduce)", false, 1200.0, 800.0));
        assert!(media_matches("(prefers-contrast: no-preference)", false, 1200.0, 800.0));
        assert!(!media_matches("(prefers-contrast: more)", false, 1200.0, 800.0));
        assert!(media_matches("(color) and (update: fast) and (scripting: enabled)", false, 1200.0, 800.0));
        assert!(!media_matches("(scripting: none)", false, 1200.0, 800.0));
        assert!(!media_matches("(inverted-colors: inverted)", false, 1200.0, 800.0));
        assert!(!media_matches("(unknown-media-feature: yes)", false, 1200.0, 800.0));
        assert!(!media_matches("not (unknown-media-feature: yes)", false, 1200.0, 800.0));

        let doc = html::parse_html(
            r#"<html><head><title>T</title><meta charset="utf-8"></head><body>
                <div id="parent">
                    <span id="unchanged" class="dup dup">A</span>
                    <span id="noop-init">B</span>
                    <span id="mutated">C</span>
                    <input id="inp" class="field">
                </div>
                <div id="dist">D</div>
            </body></html>"#,
        );
        let sheet = parse_css(
            r#"
            #parent { --brand: #123456; }
            .dup { color: var(--brand); }
            #noop-init { --nonexistent: initial; }
            #mutated { --brand: #abcdef; color: var(--brand); }
            .field::placeholder { color: #ff0000; }
            .field::selection { background-color: #00ff00; }
            .field { color: #222222; }
            .dup::before { content: ">"; color: #ff00ff; }
            @media screen, (min-width: 900px) {
                @media (prefers-color-scheme: dark) {
                    #dist { color: #00aa00; }
                }
            }
            "#,
        );
        let refs = [&sheet];
        let light_styles = compute_styles_refs(&doc, &refs, false, 1200.0, 800.0, None, None, None);
        let parent = doc.get_element_by_id("parent").unwrap();
        let unchanged = doc.get_element_by_id("unchanged").unwrap();
        let noop_init = doc.get_element_by_id("noop-init").unwrap();
        let mutated = doc.get_element_by_id("mutated").unwrap();
        let inp = doc.get_element_by_id("inp").unwrap();
        let dist = doc.get_element_by_id("dist").unwrap();

        assert!(light_styles[parent.0].vars.ptr_eq(&light_styles[unchanged.0].vars));
        assert!(light_styles[parent.0].vars.ptr_eq(&light_styles[noop_init.0].vars));
        assert!(!light_styles[parent.0].vars.ptr_eq(&light_styles[mutated.0].vars));
        assert_eq!(light_styles[unchanged.0].color, parse_color("#123456").unwrap());
        assert_eq!(light_styles[mutated.0].color, parse_color("#abcdef").unwrap());
        assert_eq!(light_styles[inp.0].color, parse_color("#222222").unwrap());
        assert_ne!(light_styles[dist.0].color, parse_color("#00aa00").unwrap());

        let dark_styles = compute_styles_refs(&doc, &refs, true, 1200.0, 800.0, None, None, None);
        assert_eq!(dark_styles[dist.0].color, parse_color("#00aa00").unwrap());

        let pseudos = compute_pseudo_styles_refs(&doc, &refs, false, 1200.0, 800.0, None, None, None, &light_styles);
        assert_eq!(pseudos.before.get(&unchanged).unwrap().content(), Some(">"));
        assert_eq!(pseudos.before.get(&unchanged).unwrap().color, parse_color("#ff00ff").unwrap());
        assert!(!pseudos.before.contains_key(&inp));

        let head = doc.query_selector(doc.root, "head").unwrap();
        assert_eq!(light_styles[head.0].display, Display::None);

        let ua_imp = parse_css("#parent { color: #010203 !important; }");
        let auth_imp = parse_css("#parent { color: #ff0000 !important; }");
        let doc_imp = html::parse_html(r#"<html><body><div id="parent" style="color: #00ff00 !important"></div></body></html>"#);
        let mut imp_styles = vec![Rc::new(ComputedStyle::default()); doc_imp.nodes.len()];
        let imp_index = CompiledStyleIndex::build_with_ua(
            Rc::new(ua_imp),
            &[Rc::new(auth_imp)],
            false,
            800.0,
            600.0,
        );
        let mut ld = Vec::new();
        let mut pd = Vec::new();
        compute_subtree_with_index(
            &doc_imp,
            doc_imp.root,
            &imp_index,
            false,
            800.0,
            600.0,
            MatchState::default(),
            &HashSet::new(),
            16.0,
            0,
            0,
            false,
            None,
            false,
            true,
            &mut imp_styles,
            None,
            &mut ld,
            &mut pd,
        );
        assert_eq!(
            imp_styles[doc_imp.get_element_by_id("parent").unwrap().0].color,
            Color { r: 1, g: 2, b: 3, a: 255 }
        );
    }

    #[test]
    fn wave2a_logical_props_border_longhands_colors_vars_and_at_rules() {
        let doc = html::parse_html(
            r#"<html><body>
                <div id="logical"></div>
                <button id="btn-w">W</button>
                <button id="btn-s">S</button>
                <button id="btn-all" style="--keep: #00ff00;">All</button>
                <ul id="ul-none"><li id="li-inh">1</li><li id="li-disc">2</li></ul>
                <div id="contents"></div>
                <div id="place"></div>
                <div id="colors"></div>
                <div id="vparent"><div id="vinit"></div><div id="vspace"></div></div>
                <div id="sup-ok"></div>
                <div id="sup-bad"></div>
                <div id="sup-not"></div>
                <div id="sup-sel"></div>
                <div id="prop-box"></div>
                <div id="cont-box"></div>
                <div id="nest" class="card"><span id="nest-child" class="title">T</span><em id="nest-sub">S</em></div>
                <div id="layer-el"></div>
                <div id="cmt-url"></div>
                <dialog id="dlg-closed"></dialog>
                <dialog id="dlg-open" open></dialog>
                <div id="pop" popover></div>
                <details id="det-closed"><summary id="det-sum">S</summary><p id="det-body">H</p></details>
                <details id="det-open" open><summary>S</summary><p id="det-open-body">V</p></details>
                <search id="srch"></search>
            </body></html>"#,
        );
        let sheet1 = parse_css(
            r#"
            @property --tw-pad {
                syntax: "<length>";
                inherits: false;
                initial-value: 14px;
            }
            @layer primer, overrides;
            @layer { div#layer-el { margin-top: 5px; } }
            #logical {
                margin-inline: auto;
                margin-block: 6px 12px;
                padding-inline: 10px 20px;
                padding-block: 4px 8px;
                inset-inline: 3px 9px;
                inset-block: 2px 7px;
                inline-size: 200px;
                block-size: 100px;
                min-inline-size: 50px;
                max-inline-size: 400px;
                min-block-size: 25px;
                max-block-size: 300px;
                border-inline: 2px solid #ff0000;
                border-block-start: 4px solid #0000ff;
                border-block-end-width: thick;
                border-block-end-color: #00ff00;
                border-start-start-radius: 9px;
            }
            #btn-w { border-width: 0; }
            #btn-s { border-style: none; }
            #btn-all { all: unset; color: var(--keep); }
            #ul-none { list-style: none; }
            #li-disc { list-style-type: disc; }
            #contents { display: contents; }
            #place { place-items: center end; place-content: space-between; place-self: start center; }
            #colors {
                color: light-dark(#112233, #ddeeff);
                background-color: color-mix(in oklab, #0000ff 50%, transparent);
                border-top-color: color-mix(in srgb, #ff0000 50%, #0000ff);
                border-bottom-color: oklch(0.62796 0.25768 29.23 / 50%);
            }
            #vparent { --x: #ff0000; --space: ; }
            #vinit { --x: initial; color: var(--x, #008000); }
            #vspace { border: var(--space, 5px solid #ff0000) 2px solid #0000ff; }
            @supports (display: grid) and (color: oklch(0% 0 0)) { #sup-ok { width: 11px; } }
            @supports not (display: grid) { #sup-bad { width: 99px; } }
            @supports (anchor-name: --a) { #sup-bad { height: 99px; } }
            @supports not (anchor-name: --a) { #sup-not { width: 22px; } }
            @supports selector(:has(*)) { #sup-sel { width: 33px; } }
            #prop-box { padding-top: var(--tw-pad); }
            @container main (inline-size >= 700px) { #cont-box { width: 44px; } }
            .card {
                padding-left: 8px;
                & .title { font-weight: bold; color: #aa0000; }
                &:hover { background-color: #111111; }
                em { font-style: italic; color: #00aa00; }
                @media (width >= 800px) { padding-right: 16px; }
            }
            #cmt-url { /* real comment */ background-image: url("https://example.com/a/*b*/c.png"); content: "a\\" /* strip */ "b"; }
            "#,
        );
        let sheet2 = parse_css(
            r#"
            @layer { #layer-el { margin-top: 15px; } }
            @layer primer.components.Tooltip { #layer-el { color: #ff0000; } }
            @layer overrides { #layer-el { color: #00ff00; } }
            "#,
        );

        let nest_id = doc.get_element_by_id("nest").unwrap();
        let styles = compute_styles_refs(
            &doc,
            &[&sheet1, &sheet2],
            false,
            1000.0,
            700.0,
            Some(nest_id),
            None,
            None,
        );

        let logical = &styles[doc.get_element_by_id("logical").unwrap().0];
        assert!(logical.margin_auto_x && logical.margin_auto_left && logical.margin_auto_right);
        assert_eq!(logical.margin.top, 6.0);
        assert_eq!(logical.margin.bottom, 12.0);
        assert_eq!(logical.padding.left, 10.0);
        assert_eq!(logical.padding.right, 20.0);
        assert_eq!(logical.padding.top, 4.0);
        assert_eq!(logical.padding.bottom, 8.0);
        assert_eq!(logical.left, SizeVal::Px(3.0));
        assert_eq!(logical.right, SizeVal::Px(9.0));
        assert_eq!(logical.top, SizeVal::Px(2.0));
        assert_eq!(logical.bottom, SizeVal::Px(7.0));
        assert_eq!(logical.width, SizeVal::Px(200.0));
        assert_eq!(logical.height, SizeVal::Px(100.0));
        assert_eq!(logical.min_width, SizeVal::Px(50.0));
        assert_eq!(logical.max_width, SizeVal::Px(400.0));
        assert_eq!(logical.min_height, SizeVal::Px(25.0));
        assert_eq!(logical.max_height, SizeVal::Px(300.0));
        assert_eq!(logical.border_width.left, 2.0);
        assert_eq!(logical.border_width.right, 2.0);
        assert_eq!(logical.border_width.top, 4.0);
        assert_eq!(logical.border_width.bottom, 5.0);
        assert_eq!(logical.border_colors[0], parse_color("#0000ff").unwrap());
        assert_eq!(logical.border_colors[1], parse_color("#ff0000").unwrap());
        assert_eq!(logical.border_colors[2], parse_color("#00ff00").unwrap());
        assert_eq!(logical.border_colors[3], parse_color("#ff0000").unwrap());
        assert_eq!(
            logical.border_radii,
            [
                CssCornerRadius::Px(9.0),
                CssCornerRadius::Px(0.0),
                CssCornerRadius::Px(0.0),
                CssCornerRadius::Px(0.0),
            ]
        );

        let btn_w = &styles[doc.get_element_by_id("btn-w").unwrap().0];
        assert_eq!(btn_w.border_width, Edges::default());
        let btn_s = &styles[doc.get_element_by_id("btn-s").unwrap().0];
        assert_eq!(btn_s.border_width, Edges::default());
        let btn_all = &styles[doc.get_element_by_id("btn-all").unwrap().0];
        assert_eq!(btn_all.padding, Edges::default());
        assert_eq!(btn_all.border_width, Edges::default());
        assert_eq!(btn_all.background, Color::TRANSPARENT);
        assert_eq!(btn_all.color, parse_color("#00ff00").unwrap());

        assert!(styles[doc.get_element_by_id("ul-none").unwrap().0].list_style_none);
        assert!(styles[doc.get_element_by_id("li-inh").unwrap().0].list_style_none);
        assert!(!styles[doc.get_element_by_id("li-disc").unwrap().0].list_style_none);
        assert_eq!(styles[doc.get_element_by_id("contents").unwrap().0].display, Display::Contents);

        let place = &styles[doc.get_element_by_id("place").unwrap().0];
        assert_eq!(place.align, AlignItems::Center);
        assert_eq!(place.justify_items, AlignItems::End);
        assert_eq!(place.justify, JustifyContent::SpaceBetween);
        assert_eq!(place.align_self, Some(AlignItems::Start));
        assert_eq!(place.justify_self, Some(AlignItems::Center));

        let colors_light = &styles[doc.get_element_by_id("colors").unwrap().0];
        assert_eq!(colors_light.color, parse_color("#112233").unwrap());
        assert_eq!(colors_light.background, Color { r: 0, g: 0, b: 255, a: 128 });
        assert_eq!(colors_light.border_colors[0], Color { r: 128, g: 0, b: 128, a: 255 });
        assert!(colors_light.border_colors[2].r >= 245 && colors_light.border_colors[2].a == 128);
        assert_eq!(parse_color("oklab(1 0 0)"), Some(Color::WHITE));
        assert_eq!(parse_color("oklab(0 0 0)"), Some(Color::BLACK));
        assert!(parse_color("color-mix(in oklch, #ff0000, #0000ff)").is_some());

        let styles_dark = compute_styles_refs(&doc, &[&sheet1, &sheet2], true, 1000.0, 700.0, None, None, None);
        assert_eq!(
            styles_dark[doc.get_element_by_id("colors").unwrap().0].color,
            parse_color("#ddeeff").unwrap()
        );

        assert_eq!(parse_len("10dvw", 16.0, 16.0, 1000.0, 500.0), Some(100.0));
        assert_eq!(parse_len("20cqi", 16.0, 16.0, 1000.0, 500.0), Some(200.0));
        assert_eq!(parse_len("50cqh", 16.0, 16.0, 1000.0, 500.0), Some(250.0));

        assert_eq!(styles[doc.get_element_by_id("vinit").unwrap().0].color, parse_color("#008000").unwrap());
        let vspace = &styles[doc.get_element_by_id("vspace").unwrap().0];
        assert_eq!(vspace.border_width.top, 2.0);
        assert_eq!(vspace.border_color, parse_color("#0000ff").unwrap());

        assert_eq!(styles[doc.get_element_by_id("sup-ok").unwrap().0].width, SizeVal::Px(11.0));
        assert_eq!(styles[doc.get_element_by_id("sup-bad").unwrap().0].width, SizeVal::Auto);
        assert_eq!(styles[doc.get_element_by_id("sup-bad").unwrap().0].height, SizeVal::Auto);
        assert_eq!(styles[doc.get_element_by_id("sup-not").unwrap().0].width, SizeVal::Px(22.0));
        assert_eq!(styles[doc.get_element_by_id("sup-sel").unwrap().0].width, SizeVal::Px(33.0));

        assert_eq!(styles[doc.get_element_by_id("prop-box").unwrap().0].padding.top, 14.0);
        assert_eq!(styles[doc.get_element_by_id("cont-box").unwrap().0].width, SizeVal::Px(44.0));
        let narrow = compute_styles_refs(&doc, &[&sheet1], false, 500.0, 700.0, None, None, None);
        assert_eq!(narrow[doc.get_element_by_id("cont-box").unwrap().0].width, SizeVal::Auto);

        assert_eq!(styles[nest_id.0].padding.left, 8.0);
        assert_eq!(styles[nest_id.0].padding.right, 16.0);
        assert_eq!(styles[nest_id.0].background, parse_color("#111111").unwrap());
        assert_ne!(styles[nest_id.0].color, parse_color("#aa0000").unwrap());
        assert_eq!(styles[doc.get_element_by_id("nest-child").unwrap().0].color, parse_color("#aa0000").unwrap());
        assert_eq!(styles[doc.get_element_by_id("nest-sub").unwrap().0].color, parse_color("#00aa00").unwrap());

        let layer_el = &styles[doc.get_element_by_id("layer-el").unwrap().0];
        assert_eq!(layer_el.color, parse_color("#00ff00").unwrap());
        assert_eq!(layer_el.margin.top, 15.0);

        assert_eq!(
            *styles[doc.get_element_by_id("cmt-url").unwrap().0].background_image(),
            BackgroundImage::Url("https://example.com/a/*b*/c.png".into())
        );
        assert_eq!(split_top_level("\\á,b", ','), vec!["\\á", "b"]);

        assert_eq!(styles[doc.get_element_by_id("dlg-closed").unwrap().0].display, Display::None);
        assert_eq!(styles[doc.get_element_by_id("dlg-open").unwrap().0].display, Display::Block);
        assert_eq!(styles[doc.get_element_by_id("pop").unwrap().0].display, Display::None);
        assert_eq!(styles[doc.get_element_by_id("det-body").unwrap().0].display, Display::None);
        assert_ne!(styles[doc.get_element_by_id("det-sum").unwrap().0].display, Display::None);
        assert_eq!(styles[doc.get_element_by_id("det-open-body").unwrap().0].display, Display::Block);
        assert_eq!(styles[doc.get_element_by_id("srch").unwrap().0].display, Display::Block);
    }

    #[test]
    fn css_vars_persistent_delta_chain_and_tombstones() {
        let mut root_css = String::from(":root { ");
        for i in 0..40 {
            root_css.push_str(&format!("--v{i}: #{i:02x}{i:02x}{i:02x}; "));
        }
        root_css.push_str(
            r#"
            }
            #c2 { --v5: #ff0000; color: var(--v5); }
            #c3 { --v10: initial; color: var(--v10, #00ff00); }
            "#,
        );
        let doc = html::parse_html(
            r#"<html><body><div id="c1"></div><div id="c2"></div><div id="c3"></div></body></html>"#,
        );
        let sheet = parse_css(&root_css);
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);

        let html_id = doc.query_selector(doc.root, "html").unwrap();
        let c1 = doc.get_element_by_id("c1").unwrap();
        let c2 = doc.get_element_by_id("c2").unwrap();
        let c3 = doc.get_element_by_id("c3").unwrap();

        let root_vars = &styles[html_id.0].vars;
        let c1_vars = &styles[c1.0].vars;
        let c2_vars = &styles[c2.0].vars;
        let c3_vars = &styles[c3.0].vars;

        assert_eq!(root_vars.len(), 40);
        assert!(root_vars.ptr_eq(c1_vars));
        assert!(!root_vars.ptr_eq(c2_vars));
        assert!(!root_vars.ptr_eq(c3_vars));

        assert_eq!(c2_vars.get("--v5").map(String::as_str), Some("#ff0000"));
        assert_eq!(root_vars.get("--v5").map(String::as_str), Some("#050505"));
        for i in 0..40 {
            if i != 5 {
                let k = format!("--v{i}");
                let expected = format!("#{i:02x}{i:02x}{i:02x}");
                assert_eq!(c2_vars.get(&k).map(String::as_str), Some(expected.as_str()));
            }
        }
        assert_eq!(styles[c2.0].color, parse_color("#ff0000").unwrap());

        assert_eq!(c3_vars.get("--v10"), None);
        assert!(!c3_vars.contains_key("--v10"));
        assert_eq!(root_vars.get("--v10").map(String::as_str), Some("#0a0a0a"));
        assert_eq!(styles[c3.0].color, parse_color("#00ff00").unwrap());

        let c2_map: HashMap<&str, &str> = c2_vars.into_iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(c2_map.len(), 40);
        assert_eq!(c2_map.get("--v5").copied(), Some("#ff0000"));
        assert_eq!(c2_map.get("--v10").copied(), Some("#0a0a0a"));

        let c3_map: HashMap<&str, &str> = c3_vars.into_iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(c3_map.len(), 39);
        assert!(!c3_map.contains_key("--v10"));

        let mut direct_parent = CssVars::default();
        assert!(direct_parent.is_empty());
        direct_parent.insert("--a".into(), "1".into());
        direct_parent.insert("--b".into(), "2".into());
        let mut direct_child = direct_parent.clone();
        assert!(direct_parent.ptr_eq(&direct_child));
        assert_eq!(direct_child.remove("--missing"), None);
        assert!(direct_parent.ptr_eq(&direct_child));
        assert_eq!(direct_child.remove("--a").as_deref(), Some("1"));
        assert!(!direct_parent.ptr_eq(&direct_child));
        assert_eq!(direct_child.get("--a"), None);
        assert_eq!(direct_parent.get("--a").map(String::as_str), Some("1"));
        assert_eq!(direct_child.remove("--b").as_deref(), Some("2"));
        assert!(direct_child.is_empty());
        assert_eq!(direct_child.len(), 0);
        assert_eq!(direct_parent.len(), 2);
    }

    #[test]
    fn background_shorthand_position_only_clears_ua_background() {
        let doc = html::parse_html(
            r#"<html><body>
                <button id="b-ua">UA</button>
                <button id="b-pos">Pos</button>
                <button id="b-center">Center</button>
                <button id="b-norep">NoRep</button>
                <button id="b-clear-img">ClearImg</button>
                <button id="b-invalid">Invalid</button>
            </body></html>"#,
        );
        let sheet = parse_css(
            r#"
            #b-pos { background: 0 0; }
            #b-center { background: center; }
            #b-norep { background: no-repeat; }
            #b-clear-img { background-image: linear-gradient(red, blue); background: 0 0; }
            #b-invalid { background: not-a-valid-bg-token; }
            "#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);

        let ua_gray = parse_color("#efefef").unwrap();
        assert_eq!(styles[doc.get_element_by_id("b-ua").unwrap().0].background, ua_gray);

        let b_pos = &styles[doc.get_element_by_id("b-pos").unwrap().0];
        assert_eq!(b_pos.background, Color::TRANSPARENT);
        assert_eq!(*b_pos.background_image(), BackgroundImage::None);
        assert_eq!(b_pos.bg_pos_x(), BgPos::Px(0.0));
        assert_eq!(b_pos.bg_pos_y(), BgPos::Px(0.0));

        let b_center = &styles[doc.get_element_by_id("b-center").unwrap().0];
        assert_eq!(b_center.background, Color::TRANSPARENT);
        assert_eq!(b_center.bg_pos_x(), BgPos::Pct(50.0));
        assert_eq!(b_center.bg_pos_y(), BgPos::Pct(50.0));

        let b_norep = &styles[doc.get_element_by_id("b-norep").unwrap().0];
        assert_eq!(b_norep.background, Color::TRANSPARENT);
        assert_eq!(b_norep.background_repeat, BgRepeat::NoRepeat);

        let b_clear_img = &styles[doc.get_element_by_id("b-clear-img").unwrap().0];
        assert_eq!(b_clear_img.background, Color::TRANSPARENT);
        assert_eq!(*b_clear_img.background_image(), BackgroundImage::None);

        assert_eq!(styles[doc.get_element_by_id("b-invalid").unwrap().0].background, ua_gray);
    }

    #[test]
    fn overflow_two_value_shorthand() {
        let doc = html::parse_html(
            r#"<html><body>
                <div id="ov1"></div>
                <div id="ov2"></div>
                <div id="ov3"></div>
                <div id="ov4"></div>
            </body></html>"#,
        );
        let sheet = parse_css(
            r#"
            #ov1 { overflow: clip visible; }
            #ov2 { overflow: hidden auto; }
            #ov3 { overflow: visible hidden; }
            #ov4 { overflow: scroll; }
            "#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 800.0, 600.0, None, None);

        let ov1 = &styles[doc.get_element_by_id("ov1").unwrap().0];
        assert_eq!(ov1.overflow_x, Overflow::Hidden);
        assert_eq!(ov1.overflow_y, Overflow::Visible);

        let ov2 = &styles[doc.get_element_by_id("ov2").unwrap().0];
        assert_eq!(ov2.overflow_x, Overflow::Hidden);
        assert_eq!(ov2.overflow_y, Overflow::Auto);

        let ov3 = &styles[doc.get_element_by_id("ov3").unwrap().0];
        assert_eq!(ov3.overflow_x, Overflow::Visible);
        assert_eq!(ov3.overflow_y, Overflow::Hidden);

        let ov4 = &styles[doc.get_element_by_id("ov4").unwrap().0];
        assert_eq!(ov4.overflow_x, Overflow::Scroll);
        assert_eq!(ov4.overflow_y, Overflow::Scroll);
    }

    #[test]
    fn phase2a_incremental_restyle_3000_nodes_surgical() {
        let mut html_buf = String::from("<html><body><ul id=\"list\">");
        for i in 0..1500 {
            if i == 750 {
                html_buf.push_str(
                    "<li class=\"row\"><span id=\"leaf-target\" class=\"lbl\"></span></li>",
                );
            } else {
                html_buf.push_str("<li class=\"row\"><span class=\"lbl\"></span></li>");
            }
        }
        html_buf.push_str("</ul></body></html>");
        let mut doc = html::parse_html(&html_buf);
        assert!(doc.nodes.len() >= 3000);

        let mut css_buf = String::new();
        for i in 0..36 {
            css_buf.push_str(&format!(".r{i} {{ padding-top: {}px; }}\n", i + 1));
        }
        css_buf.push_str(
            r#"
            .row { display: block; padding: 4px 8px; color: #222222; }
            .lbl { display: inline; color: #333333; }
            .hl { color: #ff0000; background-color: #111111; }
            .wide { width: 240px; padding-left: 16px; }
            "#,
        );
        let sheet = Rc::new(parse_css(&css_buf));
        assert_eq!(sheet.rules.len(), 40);

        let index = CompiledStyleIndex::build(&[sheet], false, 1200.0, 800.0);
        let mut styles = Vec::new();
        let leaf = doc.get_element_by_id("leaf-target").unwrap();

        let init = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1200.0,
            800.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert!(init.full_restyle);
        assert_eq!(styles.len(), doc.nodes.len());
        assert_eq!(styles[leaf.0].color, parse_color("#333333").unwrap());

        doc.add_class(leaf, "hl");
        let paint_only = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1200.0,
            800.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert!(!paint_only.full_restyle);
        assert!(paint_only.restyled_nodes >= 1 && paint_only.restyled_nodes <= 4);
        assert_eq!(paint_only.layout_dirty_nodes, 0);
        assert_eq!(styles[leaf.0].color, parse_color("#ff0000").unwrap());
        assert_eq!(styles[leaf.0].background, parse_color("#111111").unwrap());

        let noop = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1200.0,
            800.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert!(!noop.full_restyle);
        assert_eq!(noop.restyled_nodes, 0);
        assert_eq!(noop.layout_dirty_nodes, 0);

        doc.add_class(leaf, "wide");
        let layout_chg = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1200.0,
            800.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert!(!layout_chg.full_restyle);
        assert!(layout_chg.restyled_nodes >= 1 && layout_chg.restyled_nodes <= 4);
        assert_eq!(layout_chg.layout_dirty_nodes, 1);
        assert_eq!(styles[leaf.0].width, SizeVal::Px(240.0));
        assert_eq!(styles[leaf.0].padding.left, 16.0);

        doc.remove_class(leaf, "hl");
        let un_hl = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1200.0,
            800.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert!(!un_hl.full_restyle);
        assert!(un_hl.restyled_nodes >= 1 && un_hl.restyled_nodes <= 4);
        assert_eq!(un_hl.layout_dirty_nodes, 0);
        assert_eq!(styles[leaf.0].color, parse_color("#333333").unwrap());
    }

    #[test]
    fn phase2a_typed_decls_bloom_filter_and_sibling_sharing() {
        let typed_sheet = parse_css(
            r#"
            .typed {
                display: flex;
                position: relative;
                color: #123456;
                background-color: light-dark(#ffffff, #000000);
                font-size: 1.5rem;
                font-weight: 700;
                width: 50%;
                margin: 4px auto;
                padding: 8px 12px;
                gap: 6px;
                border-width: 2px;
                border-radius: 50%;
                opacity: 0.75;
                z-index: 10;
                container-type: inline-size;
                container-name: main;
                color: var(--dyn);
                width: calc(100% - 10px);
            }
            "#,
        );
        let decls = &typed_sheet.rules[0].1.decls;
        assert_eq!(decls[0].parsed, ParsedDecl::Display(Display::Flex));
        assert_eq!(decls[1].parsed, ParsedDecl::Position(Position::Relative));
        assert_eq!(
            decls[2].parsed,
            ParsedDecl::Color(ParsedColor::Static(parse_color("#123456").unwrap()))
        );
        assert_eq!(
            decls[3].parsed,
            ParsedDecl::BgColor(ParsedColor::LightDark(Color::WHITE, Color::BLACK))
        );
        assert_eq!(decls[4].parsed, ParsedDecl::FontSize(CssLen::Rem(1.5)));
        assert_eq!(decls[5].parsed, ParsedDecl::FontWeight(700));
        assert_eq!(decls[6].parsed, ParsedDecl::Width(CssSize::Pct(50.0)));
        assert_eq!(
            decls[7].parsed,
            ParsedDecl::MarginQuad(Box::new([
                CssSize::Len(CssLen::Px(4.0)),
                CssSize::Auto,
                CssSize::Len(CssLen::Px(4.0)),
                CssSize::Auto,
            ]))
        );
        assert_eq!(
            decls[8].parsed,
            ParsedDecl::PaddingQuad(Box::new([
                CssSize::Len(CssLen::Px(8.0)),
                CssSize::Len(CssLen::Px(12.0)),
                CssSize::Len(CssLen::Px(8.0)),
                CssSize::Len(CssLen::Px(12.0)),
            ]))
        );
        assert_eq!(decls[9].parsed, ParsedDecl::Gap(CssLen::Px(6.0), CssLen::Px(6.0)));
        assert_eq!(decls[10].parsed, ParsedDecl::BorderWidth(CssLen::Px(2.0)));
        assert_eq!(decls[11].parsed, ParsedDecl::BorderRadius(CssSize::Pct(50.0)));
        assert_eq!(decls[12].parsed, ParsedDecl::Opacity(0.75));
        assert_eq!(decls[13].parsed, ParsedDecl::ZIndex(Some(10)));
        assert_eq!(decls[14].parsed, ParsedDecl::ContainerType(ContainerType::InlineSize));
        assert_eq!(decls[15].parsed, ParsedDecl::ContainerName(Some("main".into())));
        assert_eq!(decls[16].parsed, ParsedDecl::Raw);
        assert_eq!(decls[17].parsed, ParsedDecl::Raw);

        let bloom_doc = html::parse_html(
            r#"<html><body>
                <div class="shell"><section id="sec"><article data-kind="post"><p id="hit" class="target">ok</p></article></section></div>
                <div class="other"><p id="miss" class="target">no</p></div>
            </body></html>"#,
        );
        let bloom_sheet = Rc::new(parse_css(
            ".shell #sec article[data-kind] .target { color: #aa00ff; }",
        ));
        let bloom_idx = CompiledStyleIndex::build(&[bloom_sheet], false, 800.0, 600.0);
        let target_bucket = bloom_idx.normal.by_class.get("target").unwrap();
        assert_ne!(target_bucket[0].ancestor_bloom, 0);
        let bloom_styles = compute_styles_refs(
            &bloom_doc,
            &[bloom_idx.sheets[1].as_ref()],
            false,
            800.0,
            600.0,
            None,
            None,
            None,
        );
        let hit = bloom_doc.get_element_by_id("hit").unwrap();
        let miss = bloom_doc.get_element_by_id("miss").unwrap();
        assert_eq!(bloom_styles[hit.0].color, parse_color("#aa00ff").unwrap());
        assert_ne!(bloom_styles[miss.0].color, parse_color("#aa00ff").unwrap());

        let mut list_html = String::from("<html><body><ul id=\"shared\">");
        for i in 0..50 {
            if i == 10 {
                list_html.push_str("<li class=\"item\" style=\"color: #00aa00\"></li>");
            } else {
                list_html.push_str("<li class=\"item\"></li>");
            }
        }
        list_html.push_str("</ul></body></html>");
        let mut share_doc = html::parse_html(&list_html);
        let ul = share_doc.get_element_by_id("shared").unwrap();
        let hovered_li = share_doc.nodes[ul.0].children[5];
        let inline_li = share_doc.nodes[ul.0].children[10];
        let plain_li = share_doc.nodes[ul.0].children[25];
        let share_sheet = Rc::new(parse_css(
            r#"
            .item { color: #112233; padding: 6px; }
            .item:hover { color: #ff00ff; }
            "#,
        ));
        let share_idx = CompiledStyleIndex::build(&[share_sheet], false, 800.0, 600.0);
        let mut share_styles = Vec::new();
        let share_stats = compute_styles_incremental(
            &mut share_doc,
            &share_idx,
            false,
            800.0,
            600.0,
            Some(hovered_li),
            None,
            None,
            MatchState::default(),
            &mut share_styles,
        );
        assert!(share_stats.shared_siblings >= 46);
        assert_eq!(share_styles[hovered_li.0].color, parse_color("#ff00ff").unwrap());
        assert_eq!(share_styles[inline_li.0].color, parse_color("#00aa00").unwrap());
        assert_eq!(share_styles[plain_li.0].color, parse_color("#112233").unwrap());
        assert_eq!(share_styles[plain_li.0].padding.top, 6.0);

        let mut nth_doc = html::parse_html(
            r#"<html><body><ul id="nth"><li class="row"></li><li class="row"></li><li class="row"></li></ul></body></html>"#,
        );
        let nth_ul = nth_doc.get_element_by_id("nth").unwrap();
        let nth_kids = nth_doc.nodes[nth_ul.0].children.clone();
        let nth_sheet = Rc::new(parse_css(
            r#"
            .row { color: #111111; }
            .row:nth-child(2) { color: #ff0000; }
            "#,
        ));
        let nth_idx = CompiledStyleIndex::build(&[nth_sheet], false, 800.0, 600.0);
        let mut nth_styles = Vec::new();
        let nth_stats = compute_styles_incremental(
            &mut nth_doc,
            &nth_idx,
            false,
            800.0,
            600.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut nth_styles,
        );
        assert_eq!(nth_stats.shared_siblings, 0);
        assert_eq!(nth_styles[nth_kids[0].0].color, parse_color("#111111").unwrap());
        assert_eq!(nth_styles[nth_kids[1].0].color, parse_color("#ff0000").unwrap());
        assert_eq!(nth_styles[nth_kids[2].0].color, parse_color("#111111").unwrap());
    }

    #[test]
    fn phase2a_shadow_dom_host_slotted_part_and_container_props() {
        let mut doc = html::parse_html(
            r#"<html class="dark"><body>
                <div id="host" class="card">
                    <span id="slotted-item" class="item">A</span>
                    <span id="unslotted" class="item" slot="missing">B</span>
                </div>
                <div id="cwrap" class="cwrap"><div id="cchild" class="cchild"></div></div>
                <div id="cshort" class="cshort"></div>
            </body></html>"#,
        );
        let host = doc.get_element_by_id("host").unwrap();
        let slotted_item = doc.get_element_by_id("slotted-item").unwrap();
        let unslotted = doc.get_element_by_id("unslotted").unwrap();
        let cwrap = doc.get_element_by_id("cwrap").unwrap();
        let cchild = doc.get_element_by_id("cchild").unwrap();
        let cshort = doc.get_element_by_id("cshort").unwrap();

        let sr = doc.attach_shadow(host, true).unwrap();
        let sh_style = doc.create_element("style", Vec::new());
        let sh_css = doc.create_text(
            r#"
            :host { display: flex; padding-top: 10px; }
            :host(.card) { border-top-width: 2px; }
            :host-context(.dark) { background-color: #112233; }
            ::slotted(.item) { color: #ff0000; font-weight: 700; }
            button { color: #444444; padding-left: 8px; }
            "#,
        );
        doc.append_child(sh_style, sh_css);
        doc.append_child(sr, sh_style);
        let slot_el = doc.create_element("slot", Vec::new());
        doc.append_child(sr, slot_el);
        let part_btn = doc.create_element("button", vec![("part".into(), "btn".into())]);
        doc.append_child(sr, part_btn);

        let outer_sheet = Rc::new(parse_css(
            r#"
            #host::part(btn) { color: #00aa00; background-color: #eeeeee; }
            #host::before { content: "hi"; color: #123456; }
            .cwrap { container-type: inline-size; container-name: card; }
            .cshort { container: sidebar / size; }
            .cchild { width: 100px; color: #0000ff; }
            @container card (min-width: 600px) {
                .cchild { width: 50cqw; color: #cc00cc; }
            }
            "#,
        ));
        let index = CompiledStyleIndex::build(&[outer_sheet], false, 1000.0, 700.0);
        assert!(index.has_container_rules);

        let mut styles = Vec::new();
        compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1000.0,
            700.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );

        assert_eq!(styles[host.0].display, Display::Flex);
        assert_eq!(styles[host.0].padding.top, 10.0);
        assert_eq!(styles[host.0].border_width.top, 2.0);
        assert_eq!(styles[host.0].background, parse_color("#112233").unwrap());

        assert_eq!(styles[slotted_item.0].color, parse_color("#ff0000").unwrap());
        assert_eq!(styles[slotted_item.0].font_weight, 700);
        assert_ne!(styles[unslotted.0].color, parse_color("#ff0000").unwrap());

        assert_eq!(styles[part_btn.0].color, parse_color("#00aa00").unwrap());
        assert_eq!(styles[part_btn.0].background, parse_color("#eeeeee").unwrap());
        assert_eq!(styles[part_btn.0].padding.left, 8.0);

        let pseudos = compute_pseudo_styles_with_index(
            &doc,
            &index,
            false,
            1000.0,
            700.0,
            None,
            None,
            None,
            &styles,
        );
        assert_eq!(
            pseudos.before.get(&host).and_then(|s| s.content()),
            Some("hi")
        );

        assert_eq!(styles[cwrap.0].container_type, ContainerType::InlineSize);
        assert_eq!(styles[cwrap.0].container_name(), Some("card"));
        assert_eq!(styles[cshort.0].container_type, ContainerType::Size);
        assert_eq!(styles[cshort.0].container_name(), Some("sidebar"));

        assert_eq!(styles[cchild.0].width, SizeVal::Px(100.0));
        assert_eq!(styles[cchild.0].color, parse_color("#0000ff").unwrap());

        let mut cchild_anc_bloom = 0u64;
        let mut cur = doc.nodes[cchild.0].parent;
        while let Some(p) = cur {
            if let NodeKind::Element(ref pe) = doc.nodes[p.0].kind {
                cchild_anc_bloom |= pe.elem_bloom;
            }
            cur = doc.nodes[p.0].parent;
        }

        let narrow = eval_container_rules_for_node(
            &doc,
            cchild,
            &styles[cwrap.0],
            &index,
            &[(Some("card"), ContainerType::InlineSize, 400.0, 300.0)],
            false,
            16.0,
            1000.0,
            700.0,
            &MatchState::default(),
            cchild_anc_bloom,
        );
        assert!(narrow.is_none());

        let wide = eval_container_rules_for_node(
            &doc,
            cchild,
            &styles[cwrap.0],
            &index,
            &[(Some("card"), ContainerType::InlineSize, 800.0, 300.0)],
            false,
            16.0,
            1000.0,
            700.0,
            &MatchState::default(),
            cchild_anc_bloom,
        )
        .expect("container rule should match at cw=800");
        assert_eq!(wide.width, SizeVal::Px(400.0));
        assert_eq!(wide.color, parse_color("#cc00cc").unwrap());
    }

    #[test]
    fn phase6_container_units_outside_at_container_rule() {
        let mut doc = html::parse_html(
            r#"<html><body>
                <div id="wrap" style="container-type: inline-size">
                    <div id="box" class="box"></div>
                    <div id="plain" class="plain"></div>
                    <div id="calc" class="calc"></div>
                    <div id="varbox" class="varbox"></div>
                    <div id="inlinebox" style="width: 10cqi; height: 20cqb;"></div>
                </div>
            </body></html>"#,
        );
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let box_id = doc.get_element_by_id("box").unwrap();
        let plain_id = doc.get_element_by_id("plain").unwrap();
        let calc_id = doc.get_element_by_id("calc").unwrap();
        let varbox_id = doc.get_element_by_id("varbox").unwrap();
        let inlinebox_id = doc.get_element_by_id("inlinebox").unwrap();

        let sheet = Rc::new(parse_css(
            r#"
            :root { --hero-w: 50cqw; }
            .box { width: 50cqw; height: 25cqh; }
            .plain { width: 120px; height: 40px; }
            .calc { width: calc(100cqw - 32px); min-width: 10cqmin; max-width: 50cqmax; }
            .varbox { width: var(--hero-w); }
            "#,
        ));
        let index = CompiledStyleIndex::build(&[sheet], false, 1920.0, 1080.0);
        assert!(index.has_any_cq_unit_rules);
        assert!(index.has_container_rules);

        let mut styles = Vec::new();
        compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1920.0,
            1080.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert!(styles[box_id.0].uses_container_units);
        assert_eq!(styles[box_id.0].width, SizeVal::Px(960.0));
        assert!(!styles[plain_id.0].uses_container_units);
        assert!(styles[calc_id.0].uses_container_units);
        assert!(styles[varbox_id.0].uses_container_units);
        assert!(styles[inlinebox_id.0].uses_container_units);

        let mut anc_bloom = 0u64;
        let mut cur = doc.nodes[box_id.0].parent;
        while let Some(p) = cur {
            if let NodeKind::Element(ref pe) = doc.nodes[p.0].kind {
                anc_bloom |= pe.elem_bloom;
            }
            cur = doc.nodes[p.0].parent;
        }

        let containers = [(None, ContainerType::InlineSize, 400.0, 200.0)];
        let recomputed = eval_container_rules_for_node(
            &doc,
            box_id,
            &styles[wrap.0],
            &index,
            &containers,
            false,
            16.0,
            1920.0,
            1080.0,
            &MatchState::default(),
            anc_bloom,
        )
        .expect("element using cqw/cqh outside @container should re-evaluate");
        assert_eq!(recomputed.width, SizeVal::Px(200.0));
        assert_eq!(recomputed.height, SizeVal::Px(50.0));
        assert!(recomputed.uses_container_units);

        let plain_res = eval_container_rules_for_node(
            &doc,
            plain_id,
            &styles[wrap.0],
            &index,
            &containers,
            false,
            16.0,
            1920.0,
            1080.0,
            &MatchState::default(),
            anc_bloom,
        );
        assert!(plain_res.is_none());

        let calc_res = eval_container_rules_for_node(
            &doc,
            calc_id,
            &styles[wrap.0],
            &index,
            &containers,
            false,
            16.0,
            1920.0,
            1080.0,
            &MatchState::default(),
            anc_bloom,
        )
        .expect("calc/cqmin/cqmax rule should re-evaluate");
        assert_eq!(calc_res.width, SizeVal::Px(368.0));
        assert_eq!(calc_res.min_width, SizeVal::Px(20.0));
        assert_eq!(calc_res.max_width, SizeVal::Px(200.0));
        assert!(calc_res.uses_container_units);

        let var_res = eval_container_rules_for_node(
            &doc,
            varbox_id,
            &styles[wrap.0],
            &index,
            &containers,
            false,
            16.0,
            1920.0,
            1080.0,
            &MatchState::default(),
            anc_bloom,
        )
        .expect("var() referencing cqw should re-evaluate");
        assert_eq!(var_res.width, SizeVal::Px(200.0));
        assert!(var_res.uses_container_units);

        let inline_res = eval_container_rules_for_node(
            &doc,
            inlinebox_id,
            &styles[wrap.0],
            &index,
            &containers,
            false,
            16.0,
            1920.0,
            1080.0,
            &MatchState::default(),
            anc_bloom,
        )
        .expect("inline cqi/cqb should re-evaluate");
        assert_eq!(inline_res.width, SizeVal::Px(40.0));
        assert_eq!(inline_res.height, SizeVal::Px(40.0));
        assert!(inline_res.uses_container_units);

        let auto_h_containers = [(None, ContainerType::InlineSize, 400.0, 0.0)];
        let auto_h_res = eval_container_rules_for_node(
            &doc,
            box_id,
            &styles[wrap.0],
            &index,
            &auto_h_containers,
            false,
            16.0,
            1920.0,
            1080.0,
            &MatchState::default(),
            anc_bloom,
        )
        .expect("inline-size container with auto height should still resolve cqw");
        assert_eq!(auto_h_res.width, SizeVal::Px(200.0));
        assert_eq!(auto_h_res.height, SizeVal::Px(270.0));
    }

    #[test]
    fn phase6c_nested_shadow_light_dark_and_mask_image() {
        let doc = html::parse_html(
            r#"<html><body>
                <mdn-color-theme id="ct">
                    <template shadowrootmode="open">
                        <style>
                            .icon::before {
                                content: "";
                                background-color: currentcolor;
                                mask-image: url(/static/ssr/theme.svg);
                            }
                        </style>
                        <div class="color-theme">
                            <span id="icon" class="icon"></span>
                            <mdn-dropdown id="dd">
                                <template shadowrootmode="open">
                                    <style>:host { display: inline-block; }</style>
                                    <slot name="button"></slot>
                                    <slot name="dropdown" hidden=""></slot>
                                </template>
                                <button slot="button">Theme</button>
                                <div slot="dropdown">OS default</div>
                            </mdn-dropdown>
                        </div>
                    </template>
                </mdn-color-theme>
                <div id="dark-card" class="dark-card"></div>
                <div id="light-card" class="light-card"></div>
                <div id="auto-card" class="auto-card"></div>
                <div id="masked" class="masked"></div>
                <div id="unmasked" class="masked unmasked"></div>
            </body></html>"#,
        );
        let sheet = parse_css(
            r#"
            :root {
                --bg: light-dark(#ffffff, #1b1b1b);
                --fg: light-dark(rgb(27, 27, 27), rgb(255, 255, 255));
                --icon-url: url(/static/ssr/chevron.svg);
                color-scheme: light dark;
            }
            .dark-card {
                background-color: var(--bg);
                color: var(--fg);
                border-color: light-dark(#cccccc, #444444);
                color-scheme: dark;
            }
            .light-card {
                color-scheme: only light;
                background: var(--bg);
                color: var(--fg);
            }
            .auto-card {
                background-color: light-dark(#ffffff, #1b1b1b);
            }
            .masked {
                background-color: currentcolor;
                -webkit-mask-image: var(--icon-url);
            }
            .unmasked {
                mask-image: none;
            }
            "#,
        );

        let styles_light = compute_styles(&doc, &[sheet.clone()], false, 1280.0, 800.0, None, None);
        let ct = doc.get_element_by_id("ct").unwrap();
        let (outer_sr, _) = doc.shadow_root_of(ct).unwrap();
        let dd = doc.query_selector(outer_sr, "mdn-dropdown").unwrap();
        let (inner_sr, _) = doc.shadow_root_of(dd).unwrap();
        let hidden_slot = doc.query_selector(inner_sr, "slot[name=\"dropdown\"]").unwrap();
        let btn_slot = doc.query_selector(inner_sr, "slot[name=\"button\"]").unwrap();
        assert_eq!(styles_light[hidden_slot.0].display, Display::None);
        assert_ne!(styles_light[btn_slot.0].display, Display::None);

        let icon_el = doc.query_selector(outer_sr, ".icon").unwrap();
        let pseudos = compute_pseudo_styles(&doc, &[sheet.clone()], false, 1280.0, 800.0, None, None, &styles_light);
        let icon_before = pseudos.before.get(&icon_el).expect("shadow ::before computed");
        assert!(icon_before.has_mask_image);
        assert_eq!(icon_before.mask_image(), Some("/static/ssr/theme.svg"));

        let dark_card = doc.get_element_by_id("dark-card").unwrap();
        let light_card = doc.get_element_by_id("light-card").unwrap();
        let auto_card = doc.get_element_by_id("auto-card").unwrap();
        let masked = doc.get_element_by_id("masked").unwrap();
        let unmasked = doc.get_element_by_id("unmasked").unwrap();

        assert_eq!(styles_light[dark_card.0].color_scheme, ColorScheme::Dark);
        assert_eq!(styles_light[dark_card.0].background, parse_color("#1b1b1b").unwrap());
        assert_eq!(styles_light[dark_card.0].color, parse_color("#ffffff").unwrap());
        assert_eq!(styles_light[dark_card.0].border_color, parse_color("#444444").unwrap());
        assert_eq!(styles_light[light_card.0].color_scheme, ColorScheme::Light);
        assert_eq!(styles_light[light_card.0].background, parse_color("#ffffff").unwrap());
        assert_eq!(styles_light[auto_card.0].background, parse_color("#ffffff").unwrap());

        let styles_dark = compute_styles(&doc, &[sheet], true, 1280.0, 800.0, None, None);
        assert_eq!(styles_dark[light_card.0].background, parse_color("#ffffff").unwrap());
        assert_eq!(styles_dark[dark_card.0].background, parse_color("#1b1b1b").unwrap());
        assert_eq!(styles_dark[auto_card.0].background, parse_color("#1b1b1b").unwrap());

        assert!(styles_light[masked.0].has_mask_image);
        assert_eq!(styles_light[masked.0].mask_image(), Some("/static/ssr/chevron.svg"));
        assert!(!styles_light[unmasked.0].has_mask_image);
        assert_eq!(styles_light[unmasked.0].mask_image(), None);
    }

    #[test]
    fn phase6e_mdn_supports_light_dark_and_color_page() {
        assert!(supports_condition_matches("(color:light-dark(red,red))", 0));
        assert!(!supports_condition_matches("not (color:light-dark(tan,tan))", 0));
        assert!(supports_condition_matches("(color: light-dark(rebeccapurple, papayawhip))", 0));
        assert!(!supports_condition_matches("not (color: light-dark(cadetblue, lightslategrey))", 0));
        assert_eq!(parse_color("tan"), Some(Color { r: 0xd2, g: 0xb4, b: 0x8c, a: 255 }));
        assert_eq!(parse_color("rebeccapurple"), Some(Color { r: 0x66, g: 0x33, b: 0x99, a: 255 }));

        let doc = html::parse_html(
            r#"<html><body><main id="page"><p id="inh">Text</p><div id="card" class="card">Card</div></main></body></html>"#,
        );
        let sheet = parse_css(
            r#"
            :root {
                color-scheme: light dark;
                --color-white: #fff;
                --color-gray-05: #1b1b1b;
                --color-background-page: #fff;
            }
            @supports (color:light-dark(red,red)) {
                :root {
                    --color-background-page: light-dark(var(--color-white), var(--color-gray-05));
                    --color-text-primary: light-dark(#000, #fff);
                }
            }
            @supports not (color:light-dark(tan,tan)) {
                :root * {
                    --color-background-page: #fff;
                }
            }
            html {
                background-color: var(--color-background-page);
                color: var(--color-text-primary);
            }
            .card {
                background-color: var(--color-background-page);
                color: var(--color-text-primary);
            }
            "#,
        );

        let html_id = doc.document_element().unwrap();
        let body_id = doc.body().unwrap();
        let inh_id = doc.get_element_by_id("inh").unwrap();
        let card_id = doc.get_element_by_id("card").unwrap();
        let dark_bg = parse_color("#1b1b1b").unwrap();
        let white = parse_color("#ffffff").unwrap();
        let black = parse_color("#000000").unwrap();

        let styles_dark = compute_styles(&doc, &[sheet.clone()], true, 1280.0, 800.0, None, None);
        assert_eq!(styles_dark[html_id.0].background, dark_bg);
        assert_eq!(styles_dark[html_id.0].color, white);
        assert_eq!(styles_dark[body_id.0].background, dark_bg);
        assert_eq!(styles_dark[body_id.0].color, white);
        assert_eq!(styles_dark[inh_id.0].color, white);
        assert_eq!(styles_dark[card_id.0].background, dark_bg);
        assert_eq!(styles_dark[card_id.0].color, white);

        let styles_light = compute_styles(&doc, &[sheet], false, 1280.0, 800.0, None, None);
        assert_eq!(styles_light[html_id.0].background, white);
        assert_eq!(styles_light[html_id.0].color, black);
        assert_eq!(styles_light[body_id.0].background, white);
        assert_eq!(styles_light[body_id.0].color, black);
        assert_eq!(styles_light[inh_id.0].color, black);
        assert_eq!(styles_light[card_id.0].background, white);
        assert_eq!(styles_light[card_id.0].color, black);

        let override_sheet = parse_css(
            r#"
            html { background-color: #1b1b1b; color: #ffffff; }
            body { background-color: #223344; }
            "#,
        );
        let styles_override = compute_styles(&doc, &[override_sheet], true, 1280.0, 800.0, None, None);
        assert_eq!(styles_override[body_id.0].background, parse_color("#223344").unwrap());
        assert_eq!(styles_override[body_id.0].color, white);
    }

    #[test]
    fn phase7b_grid_min_max_content_placeholder_and_table_attrs() {
        assert!(supports_condition_matches("selector(input::placeholder)", 0));
        let mut doc = html::parse_html(
            r#"<!doctype html><html><body>
                <div id="g" class="grid"></div>
                <input id="q" class="search" placeholder="Search">
                <center id="ctr">
                    <table id="tbl" width="85%" cellpadding="0">
                        <tr>
                            <td id="c1" width="18">1.</td>
                            <td id="c2" style="padding: 10px;">Title</td>
                        </tr>
                    </table>
                    <table id="tbl2" cellpadding="4">
                        <tr><td id="c3">Cell</td></tr>
                    </table>
                </center>
            </body></html>"#,
        );
        let sheet = parse_css(
            r#"
            .grid {
                display: grid;
                grid-template-columns: min-content minmax(0, max-content) minmax(min-content, 1fr) max-content;
            }
            .search {
                --ph: #336699;
                color: #111111;
            }
            .search::placeholder {
                color: var(--ph);
                opacity: 0.75;
            }
            .search:focus::placeholder {
                opacity: 0;
                visibility: hidden;
            }
            "#,
        );
        let index = CompiledStyleIndex::build(&[Rc::new(sheet)], false, 1280.0, 800.0);
        let mut styles = Vec::new();
        let none_state = MatchState { hovered: None, focused: None, active: None };
        let _ = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1280.0,
            800.0,
            None,
            None,
            None,
            none_state,
            &mut styles,
        );

        let g = doc.get_element_by_id("g").unwrap();
        assert_eq!(
            styles[g.0].grid_template_cols(),
            &[
                GridTrack::MinContent,
                GridTrack::MinMax(Box::new(GridTrack::Px(0.0)), Box::new(GridTrack::MaxContent)),
                GridTrack::MinMax(Box::new(GridTrack::MinContent), Box::new(GridTrack::Fr(1.0))),
                GridTrack::MaxContent,
            ]
        );

        let q = doc.get_element_by_id("q").unwrap();
        assert_eq!(styles[q.0].color, parse_color("#111111").unwrap());
        assert_eq!(styles[q.0].placeholder_color, Some(parse_color("#336699").unwrap()));
        assert!((styles[q.0].placeholder_opacity - 0.75).abs() < 1e-4);
        assert_eq!(styles[q.0].placeholder_visibility, Visibility::Visible);

        let inc = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1280.0,
            800.0,
            None,
            Some(q),
            None,
            none_state,
            &mut styles,
        );
        assert_eq!(inc.layout_dirty_nodes, 0, "focus::placeholder must be paint-only");
        assert_eq!(styles[q.0].color, parse_color("#111111").unwrap());
        assert!((styles[q.0].placeholder_opacity - 0.0).abs() < 1e-4);
        assert_eq!(styles[q.0].placeholder_visibility, Visibility::Hidden);

        let ctr = doc.get_element_by_id("ctr").unwrap();
        assert_eq!(styles[ctr.0].display, Display::Block);
        assert_eq!(styles[ctr.0].text_align, TextAlign::Center);

        let tbl = doc.get_element_by_id("tbl").unwrap();
        assert_eq!(styles[tbl.0].width, SizeVal::Pct(85.0));
        assert_eq!(styles[tbl.0].text_align, TextAlign::Left);

        let c1 = doc.get_element_by_id("c1").unwrap();
        assert_eq!(styles[c1.0].width, SizeVal::Px(18.0));
        assert_eq!(styles[c1.0].padding, Edges { top: 0.0, right: 0.0, bottom: 0.0, left: 0.0 });
        assert_eq!(styles[c1.0].text_align, TextAlign::Left);

        let c2 = doc.get_element_by_id("c2").unwrap();
        assert_eq!(styles[c2.0].padding, Edges { top: 10.0, right: 10.0, bottom: 10.0, left: 10.0 });

        let c3 = doc.get_element_by_id("c3").unwrap();
        assert_eq!(styles[c3.0].padding, Edges { top: 4.0, right: 4.0, bottom: 4.0, left: 4.0 });
    }

    #[test]
    fn phase8_css_ex_unit_mathml_annotation_and_compact_invalidation() {
        assert_eq!(parse_css_len("2.5ex"), Some(CssLen::Ex(2.5)));
        assert!((parse_len("4ex", 16.0, 16.0, 1280.0, 800.0).unwrap() - 32.0).abs() < 1e-4);
        assert!((parse_len("calc(2ex + 4px)", 16.0, 16.0, 1280.0, 800.0).unwrap() - 20.0).abs() < 1e-4);

        let mut doc = crate::web::html::parse_html(
            r#"<html><body>
                <math><semantics><mi>x</mi><annotation id="ann" encoding="application/x-tex">x^2</annotation><annotation-xml id="annx"><span>raw</span></annotation-xml></semantics></math>
                <p style="font-size:20px"><sup id="sup1">2</sup><sub id="sub1">i</sub></p>
                <div id="ex-box" style="font-size:16px; width:3.5ex; height:2ex;"></div>
                <div id="parent"><span id="panel" class="panel">Hi</span></div>
            </body></html>"#,
        );
        let sheet = parse_css(".open .panel { color: #ff0000; }");
        let index = CompiledStyleIndex::build(&[Rc::new(sheet)], false, 1280.0, 800.0);
        let mut styles = Vec::new();
        let none_state = MatchState { hovered: None, focused: None, active: None };
        let _ = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1280.0,
            800.0,
            None,
            None,
            None,
            none_state,
            &mut styles,
        );

        let ann = doc.get_element_by_id("ann").unwrap();
        let annx = doc.get_element_by_id("annx").unwrap();
        assert_eq!(styles[ann.0].display, Display::None);
        assert_eq!(styles[annx.0].display, Display::None);

        let sup1 = doc.get_element_by_id("sup1").unwrap();
        let sub1 = doc.get_element_by_id("sub1").unwrap();
        assert!((styles[sup1.0].font_size - 15.0).abs() < 1e-4);
        assert!((styles[sub1.0].font_size - 15.0).abs() < 1e-4);

        let ex_box = doc.get_element_by_id("ex-box").unwrap();
        assert_eq!(styles[ex_box.0].width, SizeVal::Px(28.0));
        assert_eq!(styles[ex_box.0].height, SizeVal::Px(16.0));

        assert_eq!(parse_svg_paint("#112233", false).as_deref(), Some("#112233"));
        assert_eq!(parse_svg_paint("rgba(255, 0, 0, 0.5)", false).as_deref(), Some("#ff000080"));
        assert_eq!(parse_svg_paint("rgba(0, 0, 0, 0)", false).as_deref(), Some("none"));
        let (p_hex, p_alpha) = split_svg_paint("#ff000080");
        assert_eq!(p_hex.as_ref(), "#ff0000");
        assert!((p_alpha.unwrap() - 128.0 / 255.0).abs() < 1e-4);
        let (r_hex, r_alpha) = split_svg_paint("rgba(0, 128, 255, 0.25)");
        assert_eq!(r_hex.as_ref(), "#0080ff");
        assert!((r_alpha.unwrap() - 64.0 / 255.0).abs() < 1e-4);

        assert!(matches!(strip_comments(".a{color:red}"), Cow::Borrowed(_)));
        assert_eq!(strip_comments(".a{/* comment */color:red}").as_ref(), ".a{color:red}");

        assert!(
            std::mem::size_of::<InvalidationSet>() <= 24,
            "InvalidationSet grew: {}",
            std::mem::size_of::<InvalidationSet>()
        );
        assert!(
            std::mem::size_of::<ParsedDecl>() <= 24,
            "ParsedDecl grew: {}",
            std::mem::size_of::<ParsedDecl>()
        );

        let parent = doc.get_element_by_id("parent").unwrap();
        let panel = doc.get_element_by_id("panel").unwrap();
        doc.add_class(parent, "open");
        let _ = compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1280.0,
            800.0,
            None,
            None,
            None,
            none_state,
            &mut styles,
        );
        assert_eq!(styles[panel.0].color, parse_color("#ff0000").unwrap());
    }

    #[test]
    fn phase9_inline_flex_grid_filter_line_clamp_table_and_ua_controls() {
        assert!(is_supported_css_prop("display", "inline-flex"));
        assert!(is_supported_css_prop("display", "inline-grid"));
        assert!(is_supported_css_prop("display", "-webkit-box"));
        assert!(is_supported_css_prop("-webkit-box-orient", "vertical"));
        assert!(is_supported_css_prop("-webkit-line-clamp", "2"));
        assert!(is_supported_css_prop("line-clamp", "3"));
        assert!(is_supported_css_prop("filter", "blur(4px) brightness(120%)"));
        assert!(is_supported_css_prop("border-collapse", "collapse"));
        assert!(is_supported_css_prop("border-spacing", "4px 8px"));
        assert!(!is_supported_css_prop("border-collapse", "bogus"));
        assert!(!is_supported_css_prop("-webkit-line-clamp", "0"));

        let doc = html::parse_html(
            r#"<html><body>
                <div id="ifx" style="display:inline-flex;"></div>
                <div id="igr" style="display:inline-grid;"></div>
                <div id="flt" style="color:#112233; filter: blur(4px) brightness(150%) contrast(80%) grayscale(50%) invert(1) opacity(50%) saturate(200%) sepia(25%) hue-rotate(90deg) drop-shadow(2px 4px 6px rgba(0, 0, 0, 0.5));"></div>
                <div id="flt-none" style="filter: blur(2px); filter: none;"></div>
                <div id="clamp-wk" style="display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:2; overflow:hidden;"></div>
                <div id="clamp-std" style="line-clamp:3;"></div>
                <div id="clamp-reset" style="display:-webkit-box; display:flex;"></div>
                <table id="t-col" style="border-collapse:collapse; border-spacing:6px 10px;">
                    <tr><td id="td-col">A</td></tr>
                </table>
                <table id="t-cs" cellspacing="5">
                    <tr><td id="td-cs">B</td></tr>
                </table>
                <table id="t-sp" style="border-spacing:4px 8px;">
                    <tr><td id="td-sp">C</td></tr>
                </table>
                <button id="ua-btn">OK</button>
                <input id="ua-in" type="text">
                <textarea id="ua-ta"></textarea>
                <select id="ua-sel"><option>A</option></select>
            </body></html>"#,
        );
        let styles = compute_styles(&doc, &[], false, 1280.0, 800.0, None, None);

        let ifx = &styles[doc.get_element_by_id("ifx").unwrap().0];
        assert_eq!(ifx.display, Display::InlineFlex);
        assert!(ifx.display.is_flex() && ifx.display.is_inline_level());

        let igr = &styles[doc.get_element_by_id("igr").unwrap().0];
        assert_eq!(igr.display, Display::InlineGrid);
        assert!(igr.display.is_grid() && igr.display.is_inline_level());

        let flt = &styles[doc.get_element_by_id("flt").unwrap().0];
        assert!(flt.is_stacking_context());
        assert_eq!(flt.filters().len(), 10);
        assert_eq!(flt.filters()[0], FilterOp::Blur(4.0));
        assert_eq!(flt.filters()[1], FilterOp::Brightness(1.5));
        assert_eq!(flt.filters()[2], FilterOp::Contrast(0.8));
        assert_eq!(flt.filters()[3], FilterOp::Grayscale(0.5));
        assert_eq!(flt.filters()[4], FilterOp::Invert(1.0));
        assert_eq!(flt.filters()[5], FilterOp::Opacity(0.5));
        assert_eq!(flt.filters()[6], FilterOp::Saturate(2.0));
        assert_eq!(flt.filters()[7], FilterOp::Sepia(0.25));
        match flt.filters()[8] {
            FilterOp::HueRotate(rad) => assert!((rad - std::f32::consts::FRAC_PI_2).abs() < 1e-4),
            ref other => panic!("expected HueRotate, got {other:?}"),
        }
        assert_eq!(
            flt.filters()[9],
            FilterOp::DropShadow {
                dx: 2.0,
                dy: 4.0,
                blur: 6.0,
                color: Color { r: 0, g: 0, b: 0, a: 128 },
            }
        );

        let flt_none = &styles[doc.get_element_by_id("flt-none").unwrap().0];
        assert!(flt_none.filters().is_empty());
        assert!(!flt_none.is_stacking_context());

        let clamp_wk = &styles[doc.get_element_by_id("clamp-wk").unwrap().0];
        assert_eq!(clamp_wk.display, Display::Block);
        assert!(clamp_wk.webkit_box && clamp_wk.webkit_box_vertical);
        assert_eq!(clamp_wk.line_clamp, 2);

        let clamp_std = &styles[doc.get_element_by_id("clamp-std").unwrap().0];
        assert!(!clamp_std.webkit_box && clamp_std.line_clamp == 3 && clamp_std.line_clamp_standard);

        let clamp_reset = &styles[doc.get_element_by_id("clamp-reset").unwrap().0];
        assert_eq!(clamp_reset.display, Display::Flex);
        assert!(!clamp_reset.webkit_box);

        let td_col = &styles[doc.get_element_by_id("td-col").unwrap().0];
        assert!(td_col.border_collapse, "border-collapse must inherit");
        assert!((td_col.border_spacing_x - 6.0).abs() < 1e-4);
        assert!((td_col.border_spacing_y - 10.0).abs() < 1e-4);

        let td_cs = &styles[doc.get_element_by_id("td-cs").unwrap().0];
        assert!((td_cs.border_spacing_x - 5.0).abs() < 1e-4);
        assert!((td_cs.border_spacing_y - 5.0).abs() < 1e-4);

        let td_sp = &styles[doc.get_element_by_id("td-sp").unwrap().0];
        assert!((td_sp.border_spacing_x - 4.0).abs() < 1e-4);
        assert!((td_sp.border_spacing_y - 8.0).abs() < 1e-4);

        let ua_btn = &styles[doc.get_element_by_id("ua-btn").unwrap().0];
        assert!(ua_btn.box_sizing_border);
        assert_eq!(ua_btn.text_align, TextAlign::Center);
        assert_eq!(ua_btn.padding, Edges { top: 1.0, right: 6.0, bottom: 1.0, left: 6.0 });
        assert!(styles[doc.get_element_by_id("ua-in").unwrap().0].box_sizing_border);
        assert!(styles[doc.get_element_by_id("ua-ta").unwrap().0].box_sizing_border);
        assert!(styles[doc.get_element_by_id("ua-sel").unwrap().0].box_sizing_border);

        assert!(
            std::mem::size_of::<ParsedDecl>() <= 24,
            "ParsedDecl grew: {}",
            std::mem::size_of::<ParsedDecl>()
        );
    }

    #[test]
    fn phase9_white_space_pre_wrap_pre_line_and_pct_padding() {
        assert!(is_supported_css_prop("white-space", "normal"));
        assert!(is_supported_css_prop("white-space", "pre"));
        assert!(is_supported_css_prop("white-space", "pre-wrap"));
        assert!(is_supported_css_prop("white-space", "break-spaces"));
        assert!(is_supported_css_prop("white-space", "pre-line"));
        assert!(is_supported_css_prop("white-space", "nowrap"));
        assert!(!is_supported_css_prop("white-space", "bogus"));

        let sheet = parse_css(
            r#"
            :root { --ws-pw: pre-wrap; --pad-pct: 0 6%; }
            #pw-sheet { white-space: pre-wrap; padding: 0 6%; }
            #bs-sheet { white-space: break-spaces; padding: 8px 6%; }
            #pl-sheet { white-space: pre-line; padding-inline: 5% 8%; padding-block: 2%; }
            #var-box { white-space: var(--ws-pw); padding: var(--pad-pct); }
            #ovr-box { padding: 12px 6%; padding-left: 16px; padding-top: 4%; }
            "#,
        );
        let doc = html::parse_html(
            r#"<html><body>
                <div id="pw-sheet"><span id="pw-child">x</span></div>
                <div id="bs-sheet"></div>
                <div id="pl-sheet"></div>
                <div id="var-box"></div>
                <div id="ovr-box"></div>
                <div id="pl-inline" style="white-space:pre-line; white-space:bogus;"></div>
                <div id="pre-inline" style="white-space:pre;"></div>
                <div id="nw-inline" style="white-space:nowrap;"></div>
            </body></html>"#,
        );
        let styles = compute_styles(&doc, &[sheet], false, 1280.0, 800.0, None, None);

        let pw = &styles[doc.get_element_by_id("pw-sheet").unwrap().0];
        assert_eq!(pw.white_space, WhiteSpace::PreWrap);
        assert!(pw.white_space.preserves_newlines() && pw.white_space.preserves_spaces() && pw.white_space.allows_wrap());
        assert_eq!(pw.padding, Edges::default());
        assert_eq!(pw.padding_pct, Edges { top: 0.0, right: 6.0, bottom: 0.0, left: 6.0 });

        let pw_child = &styles[doc.get_element_by_id("pw-child").unwrap().0];
        assert_eq!(pw_child.white_space, WhiteSpace::PreWrap);
        assert!(pw_child.padding_pct.is_zero());

        let bs = &styles[doc.get_element_by_id("bs-sheet").unwrap().0];
        assert_eq!(bs.white_space, WhiteSpace::PreWrap);
        assert_eq!(bs.padding, Edges { top: 8.0, right: 0.0, bottom: 8.0, left: 0.0 });
        assert_eq!(bs.padding_pct, Edges { top: 0.0, right: 6.0, bottom: 0.0, left: 6.0 });

        let pl = &styles[doc.get_element_by_id("pl-sheet").unwrap().0];
        assert_eq!(pl.white_space, WhiteSpace::PreLine);
        assert!(pl.white_space.preserves_newlines() && !pl.white_space.preserves_spaces() && pl.white_space.allows_wrap());
        assert_eq!(pl.padding_pct, Edges { top: 2.0, right: 8.0, bottom: 2.0, left: 5.0 });

        let var_box = &styles[doc.get_element_by_id("var-box").unwrap().0];
        assert_eq!(var_box.white_space, WhiteSpace::PreWrap);
        assert_eq!(var_box.padding_pct, Edges { top: 0.0, right: 6.0, bottom: 0.0, left: 6.0 });

        let ovr = &styles[doc.get_element_by_id("ovr-box").unwrap().0];
        assert_eq!(ovr.padding, Edges { top: 0.0, right: 0.0, bottom: 12.0, left: 16.0 });
        assert_eq!(ovr.padding_pct, Edges { top: 4.0, right: 6.0, bottom: 0.0, left: 0.0 });

        assert_eq!(styles[doc.get_element_by_id("pl-inline").unwrap().0].white_space, WhiteSpace::PreLine);
        assert_eq!(styles[doc.get_element_by_id("pre-inline").unwrap().0].white_space, WhiteSpace::Pre);
        assert_eq!(styles[doc.get_element_by_id("nw-inline").unwrap().0].white_space, WhiteSpace::NoWrap);
        assert!(std::mem::size_of::<ParsedDecl>() <= 24);
    }

    #[test]
    fn track10_style_compaction_border_radii_and_shadow_fixes() {
        use std::sync::RwLock;

        let style_sz = std::mem::size_of::<ComputedStyle>();
        assert!(
            style_sz <= 400,
            "ComputedStyle size {style_sz} exceeds 400 bytes"
        );

        let doc_r = html::parse_html(
            r#"<html><body>
                <div id="r1"></div>
                <div id="r2"></div>
                <div id="r3"></div>
                <div id="r4"></div>
                <div id="rl"></div>
                <div id="rlog"></div>
                <div id="rslash"></div>
            </body></html>"#,
        );
        let sheet_r = parse_css(
            r#"
            #r1 { border-radius: 8px; }
            #r2 { border-radius: 4px 12px; }
            #r3 { border-radius: 2px 6px 10px; }
            #r4 { border-radius: 1px 2px 3px 4px; }
            #rl { border-top-left-radius: 10px; border-bottom-right-radius: 20px; }
            #rlog { border-start-start-radius: 5px; border-end-start-radius: 15px; }
            #rslash { border-radius: 10px 20px / 5px 8px; }
            "#,
        );
        let sr = compute_styles(&doc_r, &[sheet_r], false, 800.0, 600.0, None, None);
        assert_eq!(sr[doc_r.get_element_by_id("r1").unwrap().0].border_radii, [CssCornerRadius::Px(8.0); 4]);
        assert_eq!(
            sr[doc_r.get_element_by_id("r2").unwrap().0].border_radii,
            [CssCornerRadius::Px(4.0), CssCornerRadius::Px(12.0), CssCornerRadius::Px(4.0), CssCornerRadius::Px(12.0)]
        );
        assert_eq!(
            sr[doc_r.get_element_by_id("r3").unwrap().0].border_radii,
            [CssCornerRadius::Px(2.0), CssCornerRadius::Px(6.0), CssCornerRadius::Px(10.0), CssCornerRadius::Px(6.0)]
        );
        assert_eq!(
            sr[doc_r.get_element_by_id("r4").unwrap().0].border_radii,
            [CssCornerRadius::Px(1.0), CssCornerRadius::Px(2.0), CssCornerRadius::Px(3.0), CssCornerRadius::Px(4.0)]
        );
        assert_eq!(
            sr[doc_r.get_element_by_id("rl").unwrap().0].border_radii,
            [CssCornerRadius::Px(10.0), CssCornerRadius::Px(0.0), CssCornerRadius::Px(20.0), CssCornerRadius::Px(0.0)]
        );
        assert_eq!(
            sr[doc_r.get_element_by_id("rlog").unwrap().0].border_radii,
            [CssCornerRadius::Px(5.0), CssCornerRadius::Px(0.0), CssCornerRadius::Px(0.0), CssCornerRadius::Px(15.0)]
        );
        assert_eq!(
            sr[doc_r.get_element_by_id("rslash").unwrap().0].border_radii,
            [CssCornerRadius::Px(10.0), CssCornerRadius::Px(20.0), CssCornerRadius::Px(10.0), CssCornerRadius::Px(20.0)]
        );

        let mut ov = ComputedStyle::default();
        ov.border_radii = [
            CssCornerRadius::Px(80.0),
            CssCornerRadius::Px(80.0),
            CssCornerRadius::Px(20.0),
            CssCornerRadius::Px(20.0),
        ];
        let resolved = ov.resolve_border_radii(100.0, 100.0);
        assert!((resolved[0] - 50.0).abs() < 0.01);
        assert!((resolved[1] - 50.0).abs() < 0.01);
        assert!((resolved[2] - 12.5).abs() < 0.01);
        assert!((resolved[3] - 12.5).abs() < 0.01);

        let mut doc = Document::new();
        let body = doc.create_element("body", vec![]);
        doc.append_child(doc.root, body);
        let host = doc.create_element("my-card", vec![]);
        doc.append_child(body, host);
        let light_span = doc.create_element("span", vec![("class".into(), "msg".into())]);
        doc.append_child(host, light_span);
        let shadow = doc.attach_shadow(host, true).unwrap();
        let desc = doc.create_element("div", vec![("class".into(), "desc".into())]);
        doc.append_child(shadow, desc);
        let slot = doc.create_element("slot", vec![]);
        doc.append_child(shadow, slot);

        let adopted = Arc::new(RwLock::new(
            r#"
            :host::before { content: "H"; }
            :host([data-open]) .desc { color: #ff0000; }
            slot { color: #00aa00; }
            ::slotted(span):hover { color: #0000ff; }
            ::slotted(.msg)::before { content: "*"; }
            "#
            .to_string(),
        ));
        doc.set_shadow_adopted_sheets(shadow, vec![Arc::clone(&adopted)]);

        let main_index = CompiledStyleIndex::build(&[], false, 800.0, 600.0);
        let mut styles: Vec<Rc<ComputedStyle>> = Vec::new();
        compute_styles_incremental(
            &mut doc,
            &main_index,
            false,
            800.0,
            600.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert_eq!(styles[light_span.0].color, parse_color("#00aa00").unwrap());
        assert_ne!(styles[desc.0].color, parse_color("#ff0000").unwrap());

        let pseudos = compute_pseudo_styles_with_index(
            &doc,
            &main_index,
            false,
            800.0,
            600.0,
            None,
            None,
            None,
            &styles,
        );
        assert_eq!(pseudos.before.get(&host).and_then(|s| s.content()), Some("H"));
        assert_eq!(pseudos.before.get(&light_span).and_then(|s| s.content()), Some("*"));

        let hover_styles = compute_styles_with_index(
            &doc,
            &main_index,
            false,
            800.0,
            600.0,
            Some(light_span),
            None,
            None,
        );
        assert_eq!(hover_styles[light_span.0].color, parse_color("#0000ff").unwrap());

        doc.set_attr(host, "data-open", "1");
        compute_styles_incremental(
            &mut doc,
            &main_index,
            false,
            800.0,
            600.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        assert_eq!(styles[desc.0].color, parse_color("#ff0000").unwrap());

        let compact_sheet = parse_css("div { display: flex; color: #ff0000; width: calc(10px + 20px); --x: 1; }");
        let decls = &compact_sheet.rules[0].1.decls;
        assert!(decls[0].val.is_empty());
        assert!(decls[1].val.is_empty());
        assert!(!decls[2].val.is_empty());
        assert_eq!(decls[3].val, "1");
    }
}
