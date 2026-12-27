use crate::web::css::{
    AlignItems, BackgroundImage, BgPos, BgSize, CalcExpr, Clear, Color, CompiledStyleIndex,
    ComputedStyle, ContainerType, CssCornerRadius, CursorKind, Display, Edges, FilterOp,
    FlexDirection, Float, GridLine, GridPlacement, GridTrack, JustifyContent, Overflow, Position,
    PseudoStyles, SizeVal, TextAlign, TransformOp, WhiteSpace, eval_container_rules_for_node,
};
use crate::web::dom::{
    DIRTY_CHILD_LAYOUT, DIRTY_LAYOUT, DIRTY_PAINT, DIRTY_STYLE, Document, MatchState, NodeId,
    NodeKind,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const DEFAULT_GRID_PLACEMENT: GridPlacement = GridPlacement {
    start: GridLine::Auto,
    end: GridLine::Auto,
};

const MAX_LAYOUT_DEPTH: usize = 64;
const MAX_CONTENTS_DEPTH: u8 = 16;
const MAX_INLINE_SPLIT_DEPTH: u8 = 32;
const INTRINSIC_UNCLAMPED_KEY: u32 = u32::MAX;
const MAX_LAYOUT_CACHE_ENTRIES: usize = 2_048;
const MAX_SUBTREE_BOXES_TO_CACHE: usize = 96;
const MAX_TOTAL_CACHED_BOXES: usize = 2_048;

pub trait TextMetrics {
    fn measure(
        &self,
        text: &str,
        font_px: f32,
        weight: u16,
        italic: bool,
        mono: bool,
        families: &[String],
    ) -> (f32, f32);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Mat2D(pub [f32; 6]);

impl Mat2D {
    pub fn translate(tx: f32, ty: f32) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, tx, ty])
    }

    pub fn scale(sx: f32, sy: f32) -> Self {
        Self([sx, 0.0, 0.0, sy, 0.0, 0.0])
    }

    pub fn rotate(rad: f32) -> Self {
        let (s, c) = rad.sin_cos();
        Self([c, s, -s, c, 0.0, 0.0])
    }

    pub fn skew(ax: f32, ay: f32) -> Self {
        Self([1.0, ay.tan(), ax.tan(), 1.0, 0.0, 0.0])
    }

    pub fn mul(self, rhs: Self) -> Self {
        let a = self.0;
        let b = rhs.0;
        Self([
            a[0] * b[0] + a[2] * b[1],
            a[1] * b[0] + a[3] * b[1],
            a[0] * b[2] + a[2] * b[3],
            a[1] * b[2] + a[3] * b[3],
            a[0] * b[4] + a[2] * b[5] + a[4],
            a[1] * b[4] + a[3] * b[5] + a[5],
        ])
    }

    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        let m = self.0;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }

    pub fn invert(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det.abs() < 1e-6 {
            return None;
        }
        let inv = 1.0 / det;
        Some(Self([
            d * inv,
            -b * inv,
            -c * inv,
            a * inv,
            (c * f - d * e) * inv,
            (b * e - a * f) * inv,
        ]))
    }

    pub fn for_box(screen_rect: RectF, style: &ComputedStyle) -> Self {
        let resolve_dim = |v: SizeVal, total: f32| match v {
            SizeVal::Px(px) => px,
            SizeVal::Pct(p) => total * p / 100.0,
            SizeVal::Auto => total * 0.5,
        };
        let ox = screen_rect.x + resolve_dim(style.transform_origin.0, screen_rect.w);
        let oy = screen_rect.y + resolve_dim(style.transform_origin.1, screen_rect.h);
        let mut m = Self::translate(ox, oy);
        for op in style.transform() {
            let step = match *op {
                TransformOp::Translate(tx, ty) => {
                    Self::translate(resolve_dim(tx, screen_rect.w), resolve_dim(ty, screen_rect.h))
                }
                TransformOp::Scale(sx, sy) => Self::scale(sx, sy),
                TransformOp::Rotate(rad) => Self::rotate(rad),
                TransformOp::Skew(ax, ay) => Self::skew(ax, ay),
                TransformOp::Matrix(arr) => Self(arr),
            };
            m = m.mul(step);
        }
        m.mul(Self::translate(-ox, -oy))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextSel {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl TextSel {
    pub fn normalized(self) -> Self {
        if self.y0 > self.y1 || ((self.y0 - self.y1).abs() < 4.0 && self.x0 > self.x1) {
            Self { x0: self.x1, y0: self.y1, x1: self.x0, y1: self.y0 }
        } else {
            self
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FindMatch {
    pub rect: RectF,
    pub is_fixed: bool,
    pub scroll_dx: f32,
    pub scroll_dy: f32,
    pub clip_rect: Option<RectF>,
    pub scroll_container: Option<(NodeId, f32, f32)>,
}

pub fn text_run_sel_span(run: RectF, sel: TextSel) -> Option<(f32, f32)> {
    if run.w <= 0.0 || run.h <= 0.0 {
        return None;
    }
    let s = sel.normalized();
    let run_top = run.y;
    let run_bot = run.y + run.h;
    let run_left = run.x;
    let run_right = run.x + run.w;

    if run_bot <= s.y0 || run_top > s.y1 || (run_top == s.y1 && s.y0 < s.y1) {
        return None;
    }

    let on_start = s.y0 >= run_top && s.y0 < run_bot;
    let on_end = s.y1 >= run_top && s.y1 <= run_bot;

    let (lx, rx) = match (on_start, on_end) {
        (true, true) => {
            let lo = s.x0.min(s.x1);
            let hi = s.x0.max(s.x1);
            (lo.max(run_left), hi.min(run_right))
        }
        (true, false) => (s.x0.max(run_left), run_right),
        (false, true) => (run_left, s.x1.min(run_right)),
        (false, false) => (run_left, run_right),
    };
    (rx > lx).then_some((lx, rx))
}

#[derive(Clone, Debug)]
pub enum BoxKind {
    Container,
    TextRun { text: String, link_href: Option<String>, link_node: Option<NodeId> },
    Image { src: String, alt: String, link_href: Option<String>, link_node: Option<NodeId> },
    Svg { xml: String, link_href: Option<String>, link_node: Option<NodeId> },
    Video { node: NodeId, #[cfg(test)] src: String, poster: Option<String>, controls: bool },
    Audio { node: NodeId, #[cfg(test)] src: String },
    Canvas { node: NodeId },
    Iframe { node: NodeId },
    Input { value: String, placeholder: String, password: bool, focused: bool, multiline: bool, input_kind: u8 },
    Button { label: String },
    Checkbox { checked: bool, radio: bool },
    Select { selected_label: String },
    Hr,
}

#[derive(Clone, Debug)]
pub struct LayoutBox {
    pub node: NodeId,
    pub rect: RectF,
    pub style: Rc<ComputedStyle>,
    pub kind: BoxKind,
    pub sticky_bounds: Option<RectF>,
    pub has_special_desc: bool,
    pub scroll_content_w: f32,
    pub scroll_content_h: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub children: Vec<LayoutBox>,
}

#[derive(Clone, Debug, Default)]
pub struct StackingLayers {
    pub neg: Vec<Vec<usize>>,
    pub zero: Vec<Vec<usize>>,
    pub pos: Vec<Vec<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LayoutConstraintKey {
    generation: u32,
    avail_w_q: i32,
    avail_h_q: Option<i32>,
    cb_w_q: i32,
    cb_h_q: i32,
    vp_w_q: i32,
    vp_h_q: i32,
    link_node: Option<NodeId>,
    link_href_hash: u64,
    has_pseudos: bool,
    has_container_env: bool,
    style_override_hash: u64,
}

#[derive(Clone, Debug)]
struct CachedLayoutEntry {
    key: LayoutConstraintKey,
    origin_x: f32,
    origin_y: f32,
    origin_x_q: i32,
    origin_y_q: i32,
    cb_x_q: i32,
    cb_y_q: i32,
    vp_x_q: i32,
    vp_y_q: i32,
    origin_dependent: bool,
    has_scrollable: bool,
    box_count: usize,
    boxed: LayoutBox,
}

#[derive(Default)]
pub struct LayoutCache {
    entries: HashMap<NodeId, CachedLayoutEntry>,
    intrinsic_widths: HashMap<(NodeId, u32, u32), f32>,
    total_cached_boxes: usize,
    hits: usize,
    misses: usize,
    last_focused: Option<NodeId>,
    last_img_fp: u64,
    img_fp_init: bool,
}

impl LayoutCache {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.entries.clear();
        self.intrinsic_widths.clear();
        self.total_cached_boxes = 0;
        self.hits = 0;
        self.misses = 0;
        self.last_focused = None;
        self.last_img_fp = 0;
        self.img_fp_init = false;
    }

    #[allow(dead_code)]
    pub fn clear_and_shrink(&mut self) {
        self.clear();
        self.entries.shrink_to_fit();
        self.intrinsic_widths.shrink_to_fit();
    }

    #[allow(dead_code)]
    pub fn hits(&self) -> usize {
        self.hits
    }

    #[allow(dead_code)]
    pub fn misses(&self) -> usize {
        self.misses
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

pub struct LayoutContainerEnv<'a> {
    pub index: &'a CompiledStyleIndex,
    pub dark: bool,
    pub vw: f32,
    pub vh: f32,
    pub match_state: MatchState,
}

struct ContainerPushGuard<'a> {
    stack: &'a RefCell<Vec<(Option<String>, ContainerType, f32, f32)>>,
}

impl Drop for ContainerPushGuard<'_> {
    fn drop(&mut self) {
        self.stack.borrow_mut().pop();
    }
}

struct BuildCtx<'a> {
    focused: Option<NodeId>,
    metrics: &'a dyn TextMetrics,
    img_sizes: &'a HashMap<String, (u32, u32)>,
    video_sizes: Option<&'a HashMap<NodeId, (u32, u32)>>,
    box_scrolls: &'a HashMap<NodeId, (f32, f32)>,
    pseudos: Option<&'a PseudoStyles>,
    intrinsic_w_cache: RefCell<HashMap<(NodeId, u32), f32>>,
    layout_cache: Option<RefCell<&'a mut LayoutCache>>,
    container_env: Option<&'a LayoutContainerEnv<'a>>,
    active_containers: RefCell<Vec<(Option<String>, ContainerType, f32, f32)>>,
    active_floats: RefCell<Vec<FloatRect>>,
    root_fs: f32,
    has_shadow_roots: bool,
}

#[inline]
fn creates_bfc(st: &ComputedStyle) -> bool {
    matches!(
        st.display,
        Display::Flex
            | Display::InlineFlex
            | Display::Grid
            | Display::InlineGrid
            | Display::Table
            | Display::TableCell
            | Display::InlineBlock
    ) || st.clips_overflow()
        || st.float != Float::None
        || matches!(st.position, Position::Absolute | Position::Fixed)
}

#[inline]
fn establishes_fixed_cb(st: &ComputedStyle) -> bool {
    !st.transform().is_empty() || !st.filters().is_empty()
}

impl BuildCtx<'_> {
    #[inline]
    fn container_rules_enabled(&self) -> bool {
        self.container_env.is_some_and(|e| e.index.has_container_rules)
    }

    #[inline]
    fn has_active_container_rules(&self) -> bool {
        self.container_rules_enabled() && !self.active_containers.borrow().is_empty()
    }
}

impl LayoutBox {
    fn leaf(node: NodeId, rect: RectF, style: Rc<ComputedStyle>, kind: BoxKind) -> Self {
        Self {
            node,
            rect,
            style,
            kind,
            sticky_bounds: None,
            has_special_desc: false,
            scroll_content_w: 0.0,
            scroll_content_h: 0.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            children: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct HitInfo {
    pub node: NodeId,
    pub link_href: Option<String>,
    pub link_node: Option<NodeId>,
    pub image_src: Option<String>,
    pub cursor: CursorKind,
    pub box_rect: RectF,
    pub is_input: bool,
    pub is_button: bool,
    pub is_checkbox: bool,
    pub is_select: bool,
}

#[derive(Clone, Copy)]
struct FloatRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    side: Float,
}

pub fn sticky_delta_in_port(b: &LayoutBox, scrollport_top: f32) -> f32 {
    if b.style.position != Position::Sticky {
        return 0.0;
    }
    let Some(bounds) = b.sticky_bounds else { return 0.0 };
    let top_opt = if let Some(expr) = b.style.top_calc() {
        Some(expr.eval(bounds.h))
    } else if let SizeVal::Px(top_off) = b.style.top {
        Some(top_off)
    } else {
        None
    };
    if let Some(top_off) = top_opt {
        let want = scrollport_top + top_off - b.rect.y;
        let max_d = (bounds.y + bounds.h - b.rect.h - b.rect.y).max(0.0);
        want.clamp(0.0, max_d)
    } else {
        0.0
    }
}

pub fn sticky_delta(b: &LayoutBox, scroll_y: f32) -> f32 {
    sticky_delta_in_port(b, scroll_y)
}

#[inline]
pub fn is_promoted_child(b: &LayoutBox) -> bool {
    b.style.position != Position::Static || b.style.is_stacking_context()
}

pub fn collect_stacking_layers(sc: &LayoutBox) -> StackingLayers {
    fn walk(
        cur: &LayoutBox,
        prefix: &mut Vec<usize>,
        seq: &mut usize,
        neg: &mut Vec<(i32, usize, Vec<usize>)>,
        zero: &mut Vec<Vec<usize>>,
        pos: &mut Vec<(i32, usize, Vec<usize>)>,
    ) {
        for (i, ch) in cur.children.iter().enumerate() {
            prefix.push(i);
            let positioned = ch.style.position != Position::Static;
            let creates_sc = ch.style.is_stacking_context();
            if creates_sc {
                let z = ch.style.z_index.unwrap_or(0);
                let order = *seq;
                *seq += 1;
                if z < 0 {
                    neg.push((z, order, prefix.clone()));
                } else if z > 0 {
                    pos.push((z, order, prefix.clone()));
                } else {
                    zero.push(prefix.clone());
                }
            } else if positioned {
                zero.push(prefix.clone());
                walk(ch, prefix, seq, neg, zero, pos);
            } else {
                walk(ch, prefix, seq, neg, zero, pos);
            }
            prefix.pop();
        }
    }

    let mut prefix = Vec::new();
    let mut seq = 0usize;
    let mut neg = Vec::new();
    let mut zero = Vec::new();
    let mut pos = Vec::new();
    walk(sc, &mut prefix, &mut seq, &mut neg, &mut zero, &mut pos);
    neg.sort_by_key(|&(z, order, _)| (z, order));
    pos.sort_by_key(|&(z, order, _)| (z, order));
    StackingLayers {
        neg: neg.into_iter().map(|(_, _, p)| p).collect(),
        zero,
        pos: pos.into_iter().map(|(_, _, p)| p).collect(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_layout(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    viewport_w: f32,
    viewport_h: f32,
    zoom: f32,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> (LayoutBox, f32) {
    let empty_scrolls = HashMap::new();
    build_layout_ext(
        doc,
        styles,
        viewport_w,
        viewport_h,
        zoom,
        focused,
        metrics,
        img_sizes,
        &empty_scrolls,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_layout_ext(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    viewport_w: f32,
    viewport_h: f32,
    zoom: f32,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
    pseudos: Option<&PseudoStyles>,
) -> (LayoutBox, f32) {
    build_layout_ng(
        doc,
        styles,
        viewport_w,
        viewport_h,
        zoom,
        focused,
        metrics,
        img_sizes,
        box_scrolls,
        pseudos,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_layout_ng(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    viewport_w: f32,
    viewport_h: f32,
    zoom: f32,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
    pseudos: Option<&PseudoStyles>,
    cache: Option<&mut LayoutCache>,
    container_env: Option<&LayoutContainerEnv<'_>>,
) -> (LayoutBox, f32) {
    build_layout_ng_with_videos(
        doc,
        styles,
        viewport_w,
        viewport_h,
        zoom,
        focused,
        metrics,
        img_sizes,
        box_scrolls,
        pseudos,
        cache,
        container_env,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_layout_ng_with_videos(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    viewport_w: f32,
    viewport_h: f32,
    zoom: f32,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
    pseudos: Option<&PseudoStyles>,
    mut cache: Option<&mut LayoutCache>,
    container_env: Option<&LayoutContainerEnv<'_>>,
    video_sizes: Option<&HashMap<NodeId, (u32, u32)>>,
) -> (LayoutBox, f32) {
    let z = zoom.max(0.25);
    let eff_w = (viewport_w / z).max(120.0);
    let eff_h = (viewport_h / z).max(120.0);
    let root_node = doc.body().unwrap_or(doc.root);
    let default_style = ComputedStyle::default();
    let root_style = styles.get(root_node.0).map(Rc::as_ref).unwrap_or(&default_style);
    let vp_rect = RectF { x: 0.0, y: 0.0, w: eff_w, h: eff_h };
    let has_shadow_roots = doc.nodes.iter().any(|n| n.shadow_root.is_some());

    let mut root_fs = 16.0f32;
    let mut html_container: Option<(Option<String>, ContainerType)> = None;
    let mut anc = doc.nodes.get(root_node.0).and_then(|n| n.parent);
    while let Some(pid) = anc {
        if let Some(e) = doc.elem(pid) {
            if e.tag == "html" {
                if let Some(hs) = styles.get(pid.0) {
                    root_fs = hs.font_size;
                    if hs.container_type != ContainerType::Normal {
                        html_container = Some((hs.container_name().map(str::to_owned), hs.container_type));
                    }
                }
                break;
            }
        }
        anc = doc.nodes.get(pid.0).and_then(|n| n.parent);
    }

    if let Some(lc) = cache.as_deref_mut() {
        let img_fp = img_sizes_fingerprint(img_sizes);
        if lc.img_fp_init && lc.last_img_fp != img_fp {
            lc.entries.clear();
            lc.intrinsic_widths.clear();
            lc.total_cached_boxes = 0;
        }
        lc.last_img_fp = img_fp;
        lc.img_fp_init = true;

        if lc.last_focused != focused {
            if let Some(old_f) = lc.last_focused {
                invalidate_node_and_ancestors(lc, doc, old_f);
            }
            if let Some(new_f) = focused {
                invalidate_node_and_ancestors(lc, doc, new_f);
            }
            lc.last_focused = focused;
        }

        let root_dirty = doc.nodes.get(root_node.0).map_or(0, |n| n.dirty);
        if (root_dirty & (DIRTY_LAYOUT | DIRTY_CHILD_LAYOUT)) != 0
            && !lc.intrinsic_widths.is_empty()
        {
            lc.intrinsic_widths.retain(|&(nid, node_gen, _), _| {
                doc.node_generation(nid) == node_gen
                    && is_node_layout_clean(doc, nid, has_shadow_roots)
            });
        }
    }

    let mut initial_containers = Vec::new();
    if container_env.is_some_and(|e| e.index.has_container_rules) {
        if let Some((cname, ctype)) = html_container {
            initial_containers.push((cname, ctype, eff_w, eff_h));
        }
    }

    let layout_cache = cache.as_deref_mut().map(RefCell::new);
    let ctx = BuildCtx {
        focused,
        metrics,
        img_sizes,
        video_sizes,
        box_scrolls,
        pseudos,
        intrinsic_w_cache: RefCell::new(HashMap::new()),
        layout_cache,
        container_env,
        active_containers: RefCell::new(initial_containers),
        active_floats: RefCell::new(Vec::new()),
        root_fs,
        has_shadow_roots,
    };
    let mut root_box = *layout_block(
        doc,
        styles,
        root_node,
        root_style,
        0.0,
        0.0,
        eff_w,
        Some(eff_h),
        vp_rect,
        vp_rect,
        None,
        None,
        &ctx,
        0,
    );
    if root_box.rect.w < eff_w {
        root_box.rect.w = eff_w;
    }
    mark_special_desc(&mut root_box);
    if z != 1.0 {
        let mut scaled_map = HashMap::new();
        scale_box(&mut root_box, z, &mut scaled_map);
    }
    let total_h = (root_box.rect.y + root_box.rect.h).max(scrollable_content_bottom(&root_box, true));
    (root_box, total_h)
}

fn scrollable_content_bottom(b: &LayoutBox, is_root: bool) -> f32 {
    if !is_root && b.style.position == Position::Fixed {
        return 0.0;
    }
    let mut max_b = (b.rect.y + b.rect.h).max(0.0);
    if !is_root && b.style.clips_overflow() {
        return max_b;
    }
    for ch in &b.children {
        max_b = max_b.max(scrollable_content_bottom(ch, false));
    }
    max_b
}

#[allow(dead_code)]
pub fn update_box_scroll_in_place(
    root: &mut LayoutBox,
    target: NodeId,
    req_phys_sx: f32,
    req_phys_sy: f32,
) -> Option<(f32, f32)> {
    if root.node == target && is_scrollable_style(&root.style) {
        let max_sx = if is_scrollable_axis(root.style.overflow_x) {
            (root.scroll_content_w - root.rect.w).max(0.0)
        } else {
            0.0
        };
        let max_sy = if is_scrollable_axis(root.style.overflow_y) {
            (root.scroll_content_h - root.rect.h).max(0.0)
        } else {
            0.0
        };
        let sx = if req_phys_sx.is_finite() {
            req_phys_sx.clamp(0.0, max_sx)
        } else {
            0.0
        };
        let sy = if req_phys_sy.is_finite() {
            req_phys_sy.clamp(0.0, max_sy)
        } else {
            0.0
        };
        root.scroll_x = sx;
        root.scroll_y = sy;
        return Some((sx, sy));
    }
    for child in &mut root.children {
        if let Some(res) = update_box_scroll_in_place(child, target, req_phys_sx, req_phys_sy) {
            return Some(res);
        }
    }
    None
}

#[allow(dead_code)]
pub fn update_paint_styles_in_place(
    root: &mut LayoutBox,
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    zoom: f32,
) {
    let z = zoom.max(0.25);
    update_paint_styles_inner(root, None, doc, styles, z);
}

fn dom_subtree_has_dirty(doc: &Document, root: NodeId, mask: u8) -> bool {
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(nid) = stack.pop() {
        visited += 1;
        if visited > 4096 {
            return true;
        }
        if let Some(n) = doc.nodes.get(nid.0) {
            if (n.dirty & mask) != 0 {
                return true;
            }
            for &ch in &n.children {
                stack.push(ch);
            }
        }
    }
    false
}

fn update_paint_styles_inner(
    b: &mut LayoutBox,
    parent_node: Option<NodeId>,
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    z: f32,
) {
    let same_as_parent = parent_node == Some(b.node);
    let is_bullet = same_as_parent
        && b.style.content().is_none()
        && matches!(&b.kind, BoxKind::TextRun { text, .. } if text == "•");
    if same_as_parent && !is_bullet {
        return;
    }
    if b.style.content().is_some()
        && styles
            .get(b.node.0)
            .is_some_and(|src| src.content() != b.style.content())
    {
        return;
    }

    let node_opt = doc.nodes.get(b.node.0);
    let self_dirty = node_opt.is_some_and(|n| (n.dirty & DIRTY_PAINT) != 0);
    let mut svg_paint_changed = false;
    if matches!(b.kind, BoxKind::Svg { .. }) {
        if let Some(src) = styles.get(b.node.0) {
            if b.style.color != src.color
                || b.style.svg_fill() != src.svg_fill()
                || b.style.svg_stroke() != src.svg_stroke()
            {
                svg_paint_changed = true;
                let st = Rc::make_mut(&mut b.style);
                st.color = src.color;
                if st.rare.is_some() || src.svg_fill().is_some() || src.svg_stroke().is_some() {
                    let r = st.rare_mut();
                    r.svg_fill = src.svg_fill().map(str::to_owned);
                    r.svg_stroke = src.svg_stroke().map(str::to_owned);
                }
            }
        }
    }
    if self_dirty {
        if let Some(src) = styles.get(b.node.0) {
            if is_bullet {
                let st = Rc::make_mut(&mut b.style);
                st.color = src.color;
                st.visibility = src.visibility;
                st.text_deco = src.text_deco;
                st.cursor = src.cursor;
                if st.rare.is_some() || src.svg_fill().is_some() || src.svg_stroke().is_some() {
                    let r = st.rare_mut();
                    r.svg_fill = src.svg_fill().map(str::to_owned);
                    r.svg_stroke = src.svg_stroke().map(str::to_owned);
                }
            } else if matches!(b.kind, BoxKind::TextRun { .. }) {
                let is_text_node =
                    node_opt.is_some_and(|n| matches!(n.kind, NodeKind::Text(_)));
                if is_text_node {
                    let st = Rc::make_mut(&mut b.style);
                    st.color = src.color;
                    st.visibility = src.visibility;
                    st.text_deco = src.text_deco;
                    st.cursor = src.cursor;
                    if st.rare.is_some() || src.svg_fill().is_some() || src.svg_stroke().is_some() {
                        let r = st.rare_mut();
                        r.svg_fill = src.svg_fill().map(str::to_owned);
                        r.svg_stroke = src.svg_stroke().map(str::to_owned);
                    }
                }
            } else {
                let st = Rc::make_mut(&mut b.style);
                st.color = src.color;
                st.background = src.background;
                st.has_mask_image = src.has_mask_image;
                st.background_repeat = src.background_repeat;
                st.border_color = src.border_color;
                st.border_colors = src.border_colors;
                st.visibility = src.visibility;
                st.text_deco = src.text_deco;
                st.cursor = src.cursor;
                st.opacity = src.opacity;
                st.placeholder_color = src.placeholder_color;
                st.placeholder_opacity = src.placeholder_opacity;
                st.placeholder_visibility = src.placeholder_visibility;
                if st.rare.is_some() || src.rare.is_some() {
                    let r = st.rare_mut();
                    r.background_image = src.background_image().clone();
                    r.mask_image = src.mask_image().map(str::to_owned);
                    r.background_size = match src.background_size() {
                        BgSize::Dims(sw, sh) if z != 1.0 => {
                            BgSize::Dims(scale_size(sw, z), scale_size(sh, z))
                        }
                        other => other,
                    };
                    r.bg_pos_x = match src.bg_pos_x() {
                        BgPos::Px(px) if z != 1.0 => BgPos::Px(px * z),
                        other => other,
                    };
                    r.bg_pos_y = match src.bg_pos_y() {
                        BgPos::Px(py) if z != 1.0 => BgPos::Px(py * z),
                        other => other,
                    };
                    let mut shadows = src.box_shadows().to_vec();
                    if z != 1.0 {
                        for sh in &mut shadows {
                            sh.offset_x *= z;
                            sh.offset_y *= z;
                            sh.blur *= z;
                            sh.spread *= z;
                        }
                    }
                    r.box_shadows = shadows;
                    let mut filters = src.filters().to_vec();
                    if z != 1.0 {
                        for f in &mut filters {
                            match f {
                                FilterOp::Blur(rad) => *rad *= z,
                                FilterOp::DropShadow { dx, dy, blur, .. } => {
                                    *dx *= z;
                                    *dy *= z;
                                    *blur *= z;
                                }
                                _ => {}
                            }
                        }
                    }
                    r.filters = filters;
                    r.svg_fill = src.svg_fill().map(str::to_owned);
                    r.svg_stroke = src.svg_stroke().map(str::to_owned);
                }
            }
        }
    }
    if let BoxKind::Svg { xml, .. } = &mut b.kind {
        const SVG_DIRTY_MASK: u8 = DIRTY_PAINT | DIRTY_STYLE | DIRTY_LAYOUT;
        if svg_paint_changed || self_dirty || dom_subtree_has_dirty(doc, b.node, SVG_DIRTY_MASK) {
            *xml = doc.serialize_svg_xml_styled(b.node, styles);
        }
    }

    let my_node = b.node;
    for child in &mut b.children {
        update_paint_styles_inner(child, Some(my_node), doc, styles, z);
    }
}

#[inline]
fn quantize_px(v: f32) -> i32 {
    if v.is_finite() {
        (v * 16.0)
            .round()
            .clamp(i32::MIN as f32 + 1024.0, i32::MAX as f32 - 1024.0) as i32
    } else {
        i32::MIN
    }
}

#[inline]
fn fnv_u64(mut h: u64, v: u64) -> u64 {
    h ^= v;
    h.wrapping_mul(0x1000_0000_01b3)
}

#[inline]
fn fnv_f32(h: u64, v: f32) -> u64 {
    let bits = if v == 0.0 { 0u32 } else { v.to_bits() };
    fnv_u64(h, u64::from(bits))
}

#[inline]
fn fnv_str(mut h: u64, s: &str) -> u64 {
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

#[inline]
fn fnv_size_val(h: u64, v: SizeVal) -> u64 {
    match v {
        SizeVal::Auto => fnv_u64(h, 0),
        SizeVal::Px(p) => fnv_f32(fnv_u64(h, 1), p),
        SizeVal::Pct(p) => fnv_f32(fnv_u64(h, 2), p),
    }
}

fn fnv_calc_opt(h: u64, c: Option<&CalcExpr>) -> u64 {
    fn walk(h: u64, e: &CalcExpr) -> u64 {
        match e {
            CalcExpr::Px(p) => fnv_f32(fnv_u64(h, 11), *p),
            CalcExpr::Pct(p) => fnv_f32(fnv_u64(h, 12), *p),
            CalcExpr::Add(a, b) => walk(walk(fnv_u64(h, 13), a), b),
            CalcExpr::Sub(a, b) => walk(walk(fnv_u64(h, 14), a), b),
            CalcExpr::Mul(a, k) => fnv_f32(walk(fnv_u64(h, 15), a), *k),
            CalcExpr::Div(a, k) => fnv_f32(walk(fnv_u64(h, 16), a), *k),
            CalcExpr::Min(items) => items.iter().fold(fnv_u64(h, 17), walk),
            CalcExpr::Max(items) => items.iter().fold(fnv_u64(h, 18), walk),
            CalcExpr::Clamp(lo, v, hi) => walk(walk(walk(fnv_u64(h, 19), lo), v), hi),
        }
    }
    match c {
        None => fnv_u64(h, 0),
        Some(expr) => walk(fnv_u64(h, 1), expr),
    }
}

#[inline]
fn fnv_edges(h: u64, e: Edges) -> u64 {
    let h = fnv_f32(h, e.top);
    let h = fnv_f32(h, e.right);
    let h = fnv_f32(h, e.bottom);
    fnv_f32(h, e.left)
}

fn style_override_fingerprint(styles: &[Rc<ComputedStyle>], id: NodeId, st: &ComputedStyle) -> u64 {
    if styles.get(id.0).is_some_and(|orig| std::ptr::eq(st, orig.as_ref())) {
        return 0;
    }
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    h = fnv_size_val(h, st.width);
    h = fnv_calc_opt(h, st.width_calc());
    h = fnv_size_val(h, st.min_width);
    h = fnv_calc_opt(h, st.min_width_calc());
    h = fnv_size_val(h, st.max_width);
    h = fnv_calc_opt(h, st.max_width_calc());
    h = fnv_size_val(h, st.height);
    h = fnv_calc_opt(h, st.height_calc());
    h = fnv_size_val(h, st.min_height);
    h = fnv_calc_opt(h, st.min_height_calc());
    h = fnv_size_val(h, st.max_height);
    h = fnv_calc_opt(h, st.max_height_calc());
    h = fnv_u64(h, u64::from(st.box_sizing_border));
    h = fnv_u64(h, st.display as u64);
    h = fnv_u64(h, st.position as u64);
    h = fnv_edges(h, st.margin);
    h = fnv_edges(h, st.padding);
    h = fnv_edges(h, st.padding_pct);
    h = fnv_edges(h, st.border_width);
    h = fnv_u64(h, u64::from(!st.filters().is_empty()));
    h = fnv_u64(h, u64::from(st.line_clamp));
    h = fnv_u64(h, u64::from(st.line_clamp_standard));
    h = fnv_u64(h, u64::from(st.webkit_box));
    h = fnv_u64(h, u64::from(st.webkit_box_vertical));
    h = fnv_u64(h, u64::from(st.border_collapse));
    h = fnv_f32(h, st.border_spacing_x);
    h = fnv_f32(h, st.border_spacing_y);
    h | 1
}

fn img_sizes_fingerprint(img_sizes: &HashMap<String, (u32, u32)>) -> u64 {
    let mut acc = img_sizes.len() as u64;
    for (k, &(w, h)) in img_sizes {
        let mut entry_h = 0xcbf2_9ce4_8422_2325u64;
        entry_h = fnv_str(entry_h, k);
        entry_h = fnv_u64(entry_h, u64::from(w));
        entry_h = fnv_u64(entry_h, u64::from(h));
        acc = acc.wrapping_add(entry_h);
    }
    acc
}

fn invalidate_node_and_ancestors(cache: &mut LayoutCache, doc: &Document, start: NodeId) {
    let mut cur = Some(start);
    let mut steps = 0usize;
    while let Some(id) = cur {
        if steps > 512 {
            break;
        }
        steps += 1;
        if let Some(removed) = cache.entries.remove(&id) {
            cache.total_cached_boxes = cache.total_cached_boxes.saturating_sub(removed.box_count);
        }
        cur = doc.nodes.get(id.0).and_then(|n| match n.kind {
            NodeKind::ShadowRoot { host, .. } => Some(host),
            _ => n.parent,
        });
    }
}

#[inline]
fn is_node_layout_clean(doc: &Document, id: NodeId, has_shadow_roots: bool) -> bool {
    let Some(n) = doc.nodes.get(id.0) else {
        return false;
    };
    if (n.dirty & (DIRTY_LAYOUT | DIRTY_CHILD_LAYOUT)) != 0 {
        return false;
    }
    if has_shadow_roots {
        if let Some(host) = find_shadow_host(doc, id) {
            if host != id
                && doc
                    .nodes
                    .get(host.0)
                    .is_some_and(|hn| (hn.dirty & (DIRTY_LAYOUT | DIRTY_CHILD_LAYOUT)) != 0)
            {
                return false;
            }
        }
    }
    true
}

fn analyze_cached_box(b: &LayoutBox) -> Option<(bool, bool, usize)> {
    fn walk(
        cur: &LayoutBox,
        has_local_cb: bool,
        has_local_vp: bool,
        origin_dep: &mut bool,
        has_scroll: &mut bool,
        count: &mut usize,
    ) -> bool {
        *count += 1;
        if *count > MAX_SUBTREE_BOXES_TO_CACHE {
            return false;
        }
        if is_scrollable_style(&cur.style) {
            *has_scroll = true;
        }
        let next_cb = has_local_cb
            || cur.style.position != Position::Static
            || establishes_fixed_cb(&cur.style);
        let next_vp = has_local_vp || establishes_fixed_cb(&cur.style);
        for ch in &cur.children {
            if ch.style.position == Position::Fixed && !next_vp {
                *origin_dep = true;
            } else if ch.style.position == Position::Absolute && !next_cb {
                *origin_dep = true;
            } else if ch.style.position == Position::Sticky {
                *origin_dep = true;
            }
            if !walk(ch, next_cb, next_vp, origin_dep, has_scroll, count) {
                return false;
            }
        }
        true
    }

    let mut origin_dep = matches!(
        b.style.position,
        Position::Absolute | Position::Fixed | Position::Sticky
    );
    let mut has_scroll = false;
    let mut count = 0usize;
    if !walk(b, false, false, &mut origin_dep, &mut has_scroll, &mut count) {
        return None;
    }
    Some((origin_dep, has_scroll, count))
}

fn refresh_sticky_bounds_on_resize(container: &mut LayoutBox) {
    fn apply_sticky_bounds(children: &mut [LayoutBox], parent_bounds: RectF) {
        for ch in children {
            if ch.style.position == Position::Sticky {
                ch.sticky_bounds = Some(parent_bounds);
            } else if !is_scrollable_style(&ch.style)
                && !matches!(ch.style.position, Position::Absolute | Position::Fixed)
                && ch.style.height_calc().is_none()
                && matches!(ch.style.height, SizeVal::Auto)
                && !ch.children.is_empty()
            {
                let st = &ch.style;
                let ins_l = st.border_width.left + st.padding.left;
                let ins_r = st.border_width.right + st.padding.right;
                let ins_t = st.border_width.top + st.padding.top;
                let ins_b = st.border_width.bottom + st.padding.bottom;
                let nx = parent_bounds.x.max(ch.rect.x + ins_l);
                let ny = parent_bounds.y.max(ch.rect.y + ins_t);
                let nr = (parent_bounds.x + parent_bounds.w).min(ch.rect.x + ch.rect.w - ins_r);
                let nb = (parent_bounds.y + parent_bounds.h - ins_b).max(ny);
                let inner_bounds = RectF {
                    x: nx,
                    y: ny,
                    w: (nr - nx).max(0.0),
                    h: (nb - ny).max(0.0),
                };
                apply_sticky_bounds(&mut ch.children, inner_bounds);
            }
        }
    }

    if container.children.is_empty() {
        return;
    }
    let sticky_rect = if is_scrollable_style(&container.style) {
        RectF {
            x: container.rect.x,
            y: container.rect.y,
            w: container.scroll_content_w.max(container.rect.w),
            h: container.scroll_content_h.max(container.rect.h),
        }
    } else {
        let st = &container.style;
        let ins_l = st.border_width.left + st.padding.left;
        let ins_r = st.border_width.right + st.padding.right;
        let ins_t = st.border_width.top + st.padding.top;
        let ins_b = st.border_width.bottom + st.padding.bottom;
        RectF {
            x: container.rect.x + ins_l,
            y: container.rect.y + ins_t,
            w: (container.rect.w - ins_l - ins_r).max(0.0),
            h: (container.rect.h - ins_t - ins_b).max(0.0),
        }
    };
    apply_sticky_bounds(&mut container.children, sticky_rect);
}

fn subtree_has_dirty_paint(b: &LayoutBox, doc: &Document) -> bool {
    if doc
        .nodes
        .get(b.node.0)
        .is_some_and(|n| (n.dirty & DIRTY_PAINT) != 0)
    {
        return true;
    }
    if matches!(b.kind, BoxKind::Svg { .. })
        && dom_subtree_has_dirty(doc, b.node, DIRTY_PAINT | DIRTY_STYLE | DIRTY_LAYOUT)
    {
        return true;
    }
    for ch in &b.children {
        if subtree_has_dirty_paint(ch, doc) {
            return true;
        }
    }
    false
}

fn refresh_box_scrolls(b: &mut LayoutBox, box_scrolls: &HashMap<NodeId, (f32, f32)>) {
    if is_scrollable_style(&b.style) {
        let max_sx = if is_scrollable_axis(b.style.overflow_x) {
            (b.scroll_content_w - b.rect.w).max(0.0)
        } else {
            0.0
        };
        let max_sy = if is_scrollable_axis(b.style.overflow_y) {
            (b.scroll_content_h - b.rect.h).max(0.0)
        } else {
            0.0
        };
        let (req_sx, req_sy) = box_scrolls.get(&b.node).copied().unwrap_or((0.0, 0.0));
        b.scroll_x = req_sx.clamp(0.0, max_sx);
        b.scroll_y = req_sy.clamp(0.0, max_sy);
    }
    for ch in &mut b.children {
        refresh_box_scrolls(ch, box_scrolls);
    }
}

#[inline]
fn anc_bloom_for(doc: &Document, id: NodeId) -> u64 {
    let mut bloom = 0u64;
    let mut cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    while let Some(p) = cur {
        let Some(node) = doc.nodes.get(p.0) else {
            break;
        };
        if let NodeKind::Element(ref pe) = node.kind {
            bloom |= pe.elem_bloom;
        }
        cur = node.parent;
    }
    bloom
}

enum ResolvedStyle<'s> {
    Borrowed(&'s ComputedStyle),
    Owned(Box<ComputedStyle>),
}

impl<'s> ResolvedStyle<'s> {
    #[inline]
    fn as_ref(&self) -> &ComputedStyle {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s.as_ref(),
        }
    }

    #[inline]
    fn owned_override(&self) -> Option<&ComputedStyle> {
        match self {
            Self::Borrowed(_) => None,
            Self::Owned(s) => Some(s.as_ref()),
        }
    }
}

impl<'s> std::ops::Deref for ResolvedStyle<'s> {
    type Target = ComputedStyle;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

#[inline]
fn resolve_padding_edges(st: &ComputedStyle, cb_w: f32) -> Edges {
    if st.padding_pct.is_zero() {
        return st.padding;
    }
    let w = cb_w.max(0.0);
    Edges {
        top: (st.padding.top + st.padding_pct.top * w / 100.0).max(0.0),
        right: (st.padding.right + st.padding_pct.right * w / 100.0).max(0.0),
        bottom: (st.padding.bottom + st.padding_pct.bottom * w / 100.0).max(0.0),
        left: (st.padding.left + st.padding_pct.left * w / 100.0).max(0.0),
    }
}

#[inline]
fn with_resolved_padding<'s>(st: &'s ComputedStyle, cb_w: f32) -> ResolvedStyle<'s> {
    if st.padding_pct.is_zero() {
        return ResolvedStyle::Borrowed(st);
    }
    let mut owned = Box::new(st.clone());
    owned.padding = resolve_padding_edges(st, cb_w);
    owned.padding_pct = Edges::default();
    ResolvedStyle::Owned(owned)
}

#[inline(never)]
fn resolve_child_style_slow(
    doc: &Document,
    id: NodeId,
    parent_st: &ComputedStyle,
    env: &LayoutContainerEnv<'_>,
    ctx: &BuildCtx<'_>,
) -> Option<Box<ComputedStyle>> {
    let active = ctx.active_containers.borrow();
    if active.is_empty() {
        return None;
    }
    let active_refs: Vec<(Option<&str>, ContainerType, f32, f32)> = active
        .iter()
        .map(|(name, ctype, cw, ch)| (name.as_deref(), *ctype, *cw, *ch))
        .collect();
    let anc_bloom = anc_bloom_for(doc, id);
    eval_container_rules_for_node(
        doc,
        id,
        parent_st,
        env.index,
        &active_refs,
        env.dark,
        ctx.root_fs,
        env.vw,
        env.vh,
        &env.match_state,
        anc_bloom,
    )
    .map(Box::new)
}

#[inline]
fn resolve_child_style<'s>(
    doc: &Document,
    styles: &'s [Rc<ComputedStyle>],
    id: NodeId,
    parent_st: &ComputedStyle,
    ctx: &BuildCtx<'_>,
) -> ResolvedStyle<'s> {
    if let Some(env) = ctx.container_env {
        if env.index.has_container_rules && !ctx.active_containers.borrow().is_empty() {
            if let Some(st) = resolve_child_style_slow(doc, id, parent_st, env, ctx) {
                return ResolvedStyle::Owned(st);
            }
        }
    }
    ResolvedStyle::Borrowed(&styles[id.0])
}

fn mark_special_desc(b: &mut LayoutBox) -> bool {
    let mut special = b.style.position != Position::Static || establishes_fixed_cb(&b.style);
    for c in &mut b.children {
        if mark_special_desc(c) {
            special = true;
        }
    }
    b.has_special_desc = b.children.iter().any(|c| {
        c.has_special_desc || c.style.position != Position::Static || establishes_fixed_cb(&c.style)
    });
    special
}

fn scale_size(s: SizeVal, z: f32) -> SizeVal {
    match s {
        SizeVal::Px(p) => SizeVal::Px(p * z),
        other => other,
    }
}

fn scale_calc(e: &mut CalcExpr, z: f32) {
    match e {
        CalcExpr::Px(px) => *px *= z,
        CalcExpr::Pct(_) => {}
        CalcExpr::Add(a, b) | CalcExpr::Sub(a, b) => {
            scale_calc(a, z);
            scale_calc(b, z);
        }
        CalcExpr::Mul(a, _) | CalcExpr::Div(a, _) => scale_calc(a, z),
        CalcExpr::Min(items) | CalcExpr::Max(items) => {
            for it in items {
                scale_calc(it, z);
            }
        }
        CalcExpr::Clamp(lo, val, hi) => {
            scale_calc(lo, z);
            scale_calc(val, z);
            scale_calc(hi, z);
        }
    }
}

fn scale_box(
    b: &mut LayoutBox,
    z: f32,
    scaled_map: &mut HashMap<*const ComputedStyle, Rc<ComputedStyle>>,
) {
    b.rect.x *= z;
    b.rect.y *= z;
    b.rect.w *= z;
    b.rect.h *= z;
    b.scroll_content_w *= z;
    b.scroll_content_h *= z;
    // box_scrolls stores unscaled CSS-px; callers divide wheel deltas by zoom.
    b.scroll_x *= z;
    b.scroll_y *= z;
    if let Some(sb) = &mut b.sticky_bounds {
        sb.x *= z;
        sb.y *= z;
        sb.w *= z;
        sb.h *= z;
    }
    let key = Rc::as_ptr(&b.style);
    if let Some(existing) = scaled_map.get(&key) {
        b.style = Rc::clone(existing);
    } else {
        let mut s = (*b.style).clone();
        s.font_size *= z;
        for cr in &mut s.border_radii {
            if let CssCornerRadius::Px(px) = cr {
                *px *= z;
            }
        }
        s.row_gap *= z;
        s.col_gap *= z;
        s.padding = scale_edges(s.padding, z);
        s.border_width = scale_edges(s.border_width, z);
        s.top = scale_size(s.top, z);
        s.right = scale_size(s.right, z);
        s.bottom = scale_size(s.bottom, z);
        s.left = scale_size(s.left, z);
        s.transform_origin = (
            scale_size(s.transform_origin.0, z),
            scale_size(s.transform_origin.1, z),
        );
        if let Some(r) = s.rare.as_deref_mut() {
            if let BgPos::Px(px) = r.bg_pos_x {
                r.bg_pos_x = BgPos::Px(px * z);
            }
            if let BgPos::Px(py) = r.bg_pos_y {
                r.bg_pos_y = BgPos::Px(py * z);
            }
            if let BgSize::Dims(sw, sh) = r.background_size {
                r.background_size = BgSize::Dims(scale_size(sw, z), scale_size(sh, z));
            }
            for sh in &mut r.box_shadows {
                sh.offset_x *= z;
                sh.offset_y *= z;
                sh.blur *= z;
                sh.spread *= z;
            }
            for f in &mut r.filters {
                match f {
                    FilterOp::Blur(rad) => *rad *= z,
                    FilterOp::DropShadow { dx, dy, blur, .. } => {
                        *dx *= z;
                        *dy *= z;
                        *blur *= z;
                    }
                    _ => {}
                }
            }
            for c in [
                &mut r.top_calc,
                &mut r.right_calc,
                &mut r.bottom_calc,
                &mut r.left_calc,
            ] {
                if let Some(expr) = c.as_mut() {
                    scale_calc(expr, z);
                }
            }
            for op in &mut r.transform {
                if let TransformOp::Translate(tx, ty) = op {
                    *tx = scale_size(*tx, z);
                    *ty = scale_size(*ty, z);
                }
            }
        }
        let rc = Rc::new(s);
        scaled_map.insert(key, Rc::clone(&rc));
        b.style = rc;
    }
    for c in &mut b.children {
        scale_box(c, z, scaled_map);
    }
}

fn scale_edges(e: Edges, z: f32) -> Edges {
    Edges { top: e.top * z, right: e.right * z, bottom: e.bottom * z, left: e.left * z }
}

fn find_shadow_host(doc: &Document, id: NodeId) -> Option<NodeId> {
    if doc.nodes[id.0].shadow_root.is_some() {
        return Some(id);
    }
    let mut cur = doc.nodes[id.0].parent;
    while let Some(pid) = cur {
        if let NodeKind::ShadowRoot { host, .. } = doc.nodes[pid.0].kind {
            return Some(host);
        }
        cur = doc.nodes[pid.0].parent;
    }
    None
}

fn effective_children(
    doc: &Document,
    styles: Option<&[Rc<ComputedStyle>]>,
    id: NodeId,
) -> Vec<NodeId> {
    let raw = if let Some(sr) = doc.nodes[id.0].shadow_root {
        &doc.nodes[sr.0].children
    } else {
        &doc.nodes[id.0].children
    };
    if !raw.iter().any(|&c| doc.elem(c).is_some_and(|e| e.tag == "slot")) {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity(raw.len());
    for &cid in raw {
        if !doc.elem(cid).is_some_and(|e| e.tag == "slot") {
            out.push(cid);
            continue;
        }
        let slot_hidden = match styles {
            Some(st) => st.get(cid.0).is_some_and(|s| s.display == Display::None),
            None => doc.elem(cid).is_some_and(|e| e.get_attr("hidden").is_some()),
        };
        if slot_hidden {
            continue;
        }
        if doc.owning_shadow_root(cid).is_some() {
            out.extend(doc.assigned_nodes(cid, true));
        } else {
            out.extend(doc.nodes[cid.0].children.iter().copied());
        }
    }
    out
}

fn expand_contents_children(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    nodes: &[NodeId],
    out: &mut Vec<NodeId>,
    depth: u8,
) {
    for &cid in nodes {
        if matches!(doc.nodes[cid.0].kind, NodeKind::Element(_))
            && styles.get(cid.0).is_some_and(|s| s.display == Display::Contents)
        {
            if depth < MAX_CONTENTS_DEPTH {
                let sub = effective_children(doc, Some(styles), cid);
                expand_contents_children(doc, styles, &sub, out, depth + 1);
            }
            continue;
        }
        out.push(cid);
    }
}

fn layout_children(doc: &Document, styles: &[Rc<ComputedStyle>], id: NodeId) -> Vec<NodeId> {
    let raw = effective_children(doc, Some(styles), id);
    if !raw.iter().any(|&c| {
        matches!(doc.nodes[c.0].kind, NodeKind::Element(_))
            && styles.get(c.0).is_some_and(|s| s.display == Display::Contents)
    }) {
        return raw;
    }
    let mut out = Vec::with_capacity(raw.len());
    expand_contents_children(doc, styles, &raw, &mut out, 0);
    out
}

#[inline]
fn text_node_raw_style<'a>(
    doc: &Document,
    styles: &'a [Rc<ComputedStyle>],
    text_id: NodeId,
    fallback: &'a ComputedStyle,
) -> &'a ComputedStyle {
    if doc.nodes[text_id.0]
        .parent
        .is_some_and(|p| styles.get(p.0).is_some_and(|ps| ps.display == Display::Contents))
    {
        &styles[text_id.0]
    } else {
        fallback
    }
}

#[inline]
fn text_node_style(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    text_id: NodeId,
    fallback: &ComputedStyle,
) -> Rc<ComputedStyle> {
    Rc::new(ComputedStyle::inherit_from(text_node_raw_style(doc, styles, text_id, fallback)))
}

#[inline]
fn is_replaced_or_control_tag(tag: &str) -> bool {
    matches!(
        tag,
        "img" | "svg" | "video" | "audio" | "canvas" | "iframe" | "input" | "button" | "textarea" | "select"
    )
}

#[inline]
fn is_block_level_display(d: Display) -> bool {
    matches!(
        d,
        Display::Block
            | Display::Flex
            | Display::Grid
            | Display::Table
            | Display::TableRow
            | Display::TableCell
            | Display::ListItem
    )
}

#[inline]
fn is_splittable_inline(doc: &Document, styles: &[Rc<ComputedStyle>], id: NodeId) -> bool {
    let Some(e) = doc.elem(id) else {
        return false;
    };
    styles[id.0].display == Display::Inline
        && !is_replaced_or_control_tag(e.tag.as_str())
        && e.tag != "br"
}

fn inline_contains_block_or_oof(
    doc: &Document,
    id: NodeId,
    styles: &[Rc<ComputedStyle>],
    depth: u8,
) -> bool {
    if depth >= MAX_INLINE_SPLIT_DEPTH || !is_splittable_inline(doc, styles, id) {
        return false;
    }
    for cid in layout_children(doc, styles, id) {
        if !matches!(doc.nodes[cid.0].kind, NodeKind::Element(_)) {
            continue;
        }
        let cst = &styles[cid.0];
        if cst.display == Display::None {
            continue;
        }
        if matches!(cst.position, Position::Absolute | Position::Fixed)
            || cst.float != Float::None
            || is_block_level_display(cst.display)
        {
            return true;
        }
        if cst.display == Display::Inline && inline_contains_block_or_oof(doc, cid, styles, depth + 1) {
            return true;
        }
    }
    false
}

fn contents_ancestor_link<'a>(
    doc: &'a Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
) -> Option<(&'a str, NodeId)> {
    let mut cur = doc.nodes[id.0].parent;
    let mut steps = 0u8;
    while let Some(pid) = cur {
        if steps >= MAX_CONTENTS_DEPTH
            || !styles.get(pid.0).is_some_and(|s| s.display == Display::Contents)
        {
            break;
        }
        if let Some(href) = doc
            .elem(pid)
            .filter(|e| e.tag == "a")
            .and_then(|e| e.get_attr("href"))
        {
            return Some((href, pid));
        }
        cur = doc.nodes[pid.0].parent;
        steps += 1;
    }
    None
}

#[inline]
fn is_scrollable_axis(ov: Overflow) -> bool {
    matches!(ov, Overflow::Auto | Overflow::Scroll)
}

#[inline]
pub fn is_scrollable_style(st: &ComputedStyle) -> bool {
    is_scrollable_axis(st.overflow_x) || is_scrollable_axis(st.overflow_y)
}

fn resolve_len_calc(v: SizeVal, calc: Option<&CalcExpr>, basis: f32) -> Option<f32> {
    if let Some(expr) = calc {
        Some(expr.eval(basis))
    } else {
        match v {
            SizeVal::Px(px) => Some(px),
            SizeVal::Pct(p) => Some(basis * p / 100.0),
            SizeVal::Auto => None,
        }
    }
}

fn resolve_opt_len_calc(v: SizeVal, calc: Option<&CalcExpr>, basis: Option<f32>) -> Option<f32> {
    if let Some(expr) = calc {
        if expr.has_pct() {
            basis.map(|b| expr.eval(b))
        } else {
            Some(expr.eval(0.0))
        }
    } else {
        resolve_opt_len(v, basis)
    }
}

fn clamp_box_width(mut w: f32, avail: f32, st: &ComputedStyle) -> f32 {
    let pad_b = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    if let Some(expr) = st.max_width_calc() {
        let px = expr.eval(avail);
        w = w.min(if st.box_sizing_border || expr.has_pct() { px } else { px + pad_b });
    } else {
        match st.max_width {
            SizeVal::Px(px) => w = w.min(if st.box_sizing_border { px } else { px + pad_b }),
            SizeVal::Pct(pct) => w = w.min(avail * pct / 100.0),
            SizeVal::Auto => {}
        }
    }
    if let Some(expr) = st.min_width_calc() {
        let px = expr.eval(avail);
        w = w.max(if st.box_sizing_border || expr.has_pct() { px } else { px + pad_b });
    } else {
        match st.min_width {
            SizeVal::Px(px) => w = w.max(if st.box_sizing_border { px } else { px + pad_b }),
            SizeVal::Pct(pct) => w = w.max(avail * pct / 100.0),
            SizeVal::Auto => {}
        }
    }
    w.max(0.0)
}

fn resolve_width(avail: f32, st: &ComputedStyle) -> f32 {
    let pad_b = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let margin_x = if st.margin_auto_left { 0.0 } else { st.margin.left }
        + if st.margin_auto_right { 0.0 } else { st.margin.right };
    let w = if let Some(expr) = st.width_calc() {
        let px = expr.eval(avail);
        if st.box_sizing_border {
            px.max(pad_b)
        } else if expr.has_pct() {
            px
        } else {
            px + pad_b
        }
    } else {
        match st.width {
            SizeVal::Px(px) => {
                if st.box_sizing_border {
                    px.max(pad_b)
                } else {
                    px + pad_b
                }
            }
            SizeVal::Pct(pct) => avail * pct / 100.0,
            SizeVal::Auto => (avail - margin_x).max(0.0),
        }
    };
    clamp_box_width(w, avail, st)
}

fn resolve_opt_len(v: SizeVal, basis: Option<f32>) -> Option<f32> {
    match v {
        SizeVal::Px(px) => Some(px),
        SizeVal::Pct(p) => basis.map(|b| b * p / 100.0),
        SizeVal::Auto => None,
    }
}

fn float_span_at(floats: &[FloatRect], y: f32, min_x: f32, max_w: f32) -> (f32, f32, bool) {
    let base_w = max_w.max(0.0);
    if floats.is_empty() {
        return (min_x, base_w, false);
    }
    let mut left = min_x;
    let mut right = min_x + base_w;
    let mut overlapped = false;
    for f in floats {
        if y >= f.y && y < f.y + f.h {
            overlapped = true;
            if f.side == Float::Left {
                left = left.max(f.x + f.w);
            } else if f.side == Float::Right {
                right = right.min(f.x);
            }
        }
    }
    (left, (right - left).max(0.0), overlapped)
}

fn clear_y(floats: &[FloatRect], cur_y: f32, clear: Clear) -> f32 {
    let mut y = cur_y;
    for f in floats {
        let hit = match clear {
            Clear::Left => f.side == Float::Left,
            Clear::Right => f.side == Float::Right,
            Clear::Both => f.side != Float::None,
            Clear::None => false,
        };
        if hit {
            y = y.max(f.y + f.h);
        }
    }
    y
}

fn parse_attr_len(val: &str) -> Option<f32> {
    let s = val.trim();
    let num = s.strip_suffix("px").or_else(|| s.strip_suffix("PX")).unwrap_or(s).trim();
    if num.is_empty() || num.ends_with('%') {
        return None;
    }
    num.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

fn parse_svg_attr_len(val: &str, basis: Option<f32>, em: f32) -> Option<f32> {
    let s = val.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(pct) = s.strip_suffix('%') {
        let p = pct.trim().parse::<f32>().ok()?;
        let b = basis?;
        return (p.is_finite() && p > 0.0 && b > 0.0).then_some(b * p / 100.0);
    }
    let low = s.to_ascii_lowercase();
    if let Some(rem) = low.strip_suffix("rem") {
        let v = rem.trim().parse::<f32>().ok()?;
        return (v.is_finite() && v > 0.0).then_some(v * 16.0);
    }
    if let Some(em_s) = low.strip_suffix("em") {
        let v = em_s.trim().parse::<f32>().ok()?;
        return (v.is_finite() && v > 0.0).then_some(v * em);
    }
    if let Some(ex_s) = low.strip_suffix("ex") {
        let v = ex_s.trim().parse::<f32>().ok()?;
        let fs = if em.is_finite() && em > 0.0 { em } else { 16.0 };
        return (v.is_finite() && v > 0.0).then_some(v * 0.5 * fs);
    }
    parse_attr_len(s)
}

fn svg_intrinsic_size(
    doc: &Document,
    id: NodeId,
    st: &ComputedStyle,
    avail_w: Option<f32>,
    avail_h: Option<f32>,
) -> (f32, f32) {
    let Some(e) = doc.elem(id) else {
        return (24.0, 24.0);
    };
    let attr_w = e
        .get_attr("width")
        .and_then(|v| parse_svg_attr_len(v, avail_w, st.font_size));
    let attr_h = e
        .get_attr("height")
        .and_then(|v| parse_svg_attr_len(v, avail_h, st.font_size));
    let vb = e.get_attr("viewBox").and_then(|s| {
        let nums: Vec<f32> = s
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse::<f32>().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            Some((nums[2], nums[3]))
        } else {
            None
        }
    });
    match (attr_w, attr_h, vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((vw, vh))) => (w, (w * vh / vw).max(1.0)),
        (None, Some(h), Some((vw, vh))) => ((h * vw / vh).max(1.0), h),
        (Some(w), None, None) => (w, w),
        (None, Some(h), None) => (h, h),
        (None, None, Some((vw, vh))) => (vw, vh),
        (None, None, None) => (24.0, 24.0),
    }
}

fn canvas_intrinsic_size(doc: &Document, id: NodeId) -> (f32, f32) {
    if let Some(cb) = doc.canvases.get(&id) {
        return (cb.width as f32, cb.height as f32);
    }
    let e = doc.elem(id);
    let w = e
        .and_then(|el| el.get_attr("width"))
        .and_then(parse_attr_len)
        .map(|v| v.clamp(1.0, 4096.0))
        .unwrap_or(300.0);
    let h = e
        .and_then(|el| el.get_attr("height"))
        .and_then(parse_attr_len)
        .map(|v| v.clamp(1.0, 4096.0))
        .unwrap_or(150.0);
    (w, h)
}

#[cfg(test)]
fn media_src(doc: &Document, id: NodeId) -> String {
    if let Some(s) = doc.elem(id).and_then(|e| e.get_attr("src")).map(str::trim).filter(|s| !s.is_empty()) {
        return s.to_string();
    }
    for cid in effective_children(doc, None, id) {
        if let Some(ce) = doc.elem(cid) {
            if ce.tag == "source" {
                if let Some(s) = ce.get_attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                    return s.to_string();
                }
            }
        }
    }
    String::new()
}

fn to_content_dim(val: f32, pad: f32, border_box: bool) -> f32 {
    if border_box { (val - pad).max(0.0) } else { val.max(0.0) }
}

fn compute_replaced_size(
    st: &ComputedStyle,
    nat_w: f32,
    nat_h: f32,
    avail_w: f32,
    avail_h: Option<f32>,
) -> (f32, f32) {
    let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let pad_y = st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    let css_ar = st.aspect_ratio.filter(|&r| r.is_finite() && r > 0.0);
    let w_opt = resolve_opt_len_calc(st.width, st.width_calc(), Some(avail_w))
        .map(|v| to_content_dim(v, pad_x, st.box_sizing_border));
    let h_opt = resolve_opt_len_calc(st.height, st.height_calc(), avail_h)
        .map(|v| to_content_dim(v, pad_y, st.box_sizing_border));
    let (mut w, mut h) = match (w_opt, h_opt) {
        (Some(ew), Some(eh)) => (ew, eh),
        (Some(ew), None) => {
            if let Some(r) = css_ar {
                let ch = if st.box_sizing_border { ((ew + pad_x) / r - pad_y).max(0.0) } else { ew / r };
                (ew, ch)
            } else if nat_w > 0.0 && nat_h > 0.0 {
                (ew, ew * nat_h / nat_w)
            } else {
                (ew, nat_h.max(1.0))
            }
        }
        (None, Some(eh)) => {
            if let Some(r) = css_ar {
                let cw = if st.box_sizing_border { ((eh + pad_y) * r - pad_x).max(0.0) } else { eh * r };
                (cw, eh)
            } else if nat_w > 0.0 && nat_h > 0.0 {
                (eh * nat_w / nat_h, eh)
            } else {
                (nat_w.max(1.0), eh)
            }
        }
        (None, None) => {
            if let Some(r) = css_ar {
                let ch = if st.box_sizing_border { ((nat_w + pad_x) / r - pad_y).max(0.0) } else { nat_w / r };
                (nat_w, ch)
            } else {
                (nat_w, nat_h)
            }
        }
    };
    if let Some(mw) = resolve_opt_len_calc(st.max_width, st.max_width_calc(), Some(avail_w))
        .map(|v| to_content_dim(v, pad_x, st.box_sizing_border))
    {
        if w > mw && w > 0.0 {
            let ratio = mw / w;
            w = mw;
            if h_opt.is_none() {
                h *= ratio;
            }
        }
    }
    if let Some(mn) = resolve_opt_len_calc(st.min_width, st.min_width_calc(), Some(avail_w))
        .map(|v| to_content_dim(v, pad_x, st.box_sizing_border))
    {
        if w < mn {
            if h_opt.is_none() && w > 0.0 {
                h *= mn / w;
            }
            w = mn;
        }
    }
    if let Some(mh) = resolve_opt_len_calc(st.max_height, st.max_height_calc(), avail_h)
        .map(|v| to_content_dim(v, pad_y, st.box_sizing_border))
    {
        if h > mh && h > 0.0 {
            let ratio = mh / h;
            h = mh;
            if w_opt.is_none() {
                w *= ratio;
            }
        }
    }
    if let Some(mnh) = resolve_opt_len_calc(st.min_height, st.min_height_calc(), avail_h)
        .map(|v| to_content_dim(v, pad_y, st.box_sizing_border))
    {
        if h < mnh {
            if w_opt.is_none() && h > 0.0 {
                w *= mnh / h;
            }
            h = mnh;
        }
    }
    (w.max(0.0), h.max(0.0))
}

#[allow(clippy::too_many_arguments)]
fn replaced_kind_and_size(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    tag: &str,
    avail_w: f32,
    avail_h: Option<f32>,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    video_sizes: Option<&HashMap<NodeId, (u32, u32)>>,
) -> Option<(BoxKind, f32, f32)> {
    match tag {
        "svg" => {
            let (nw, nh) = svg_intrinsic_size(doc, id, st, Some(avail_w), avail_h);
            let (w, h) = compute_replaced_size(st, nw, nh, avail_w, avail_h);
            let xml = doc.serialize_svg_xml_styled(id, styles);
            Some((
                BoxKind::Svg {
                    xml,
                    link_href: link_href.map(String::from),
                    link_node,
                },
                w,
                h,
            ))
        }
        "video" => {
            let e = doc.elem(id)?;
            #[cfg(test)]
            let src = media_src(doc, id);
            let poster = e
                .get_attr("poster")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let controls = e.get_attr("controls").is_some();
            let (meta_w, meta_h) = video_sizes
                .and_then(|m| m.get(&id).copied())
                .filter(|&(vw, vh)| vw > 0 && vh > 0)
                .map_or((300.0, 150.0), |(vw, vh)| (vw as f32, vh as f32));
            let nw = e.get_attr("width").and_then(parse_attr_len).unwrap_or(meta_w);
            let nh = e.get_attr("height").and_then(parse_attr_len).unwrap_or(
                if e.get_attr("width").is_some() {
                    nw * meta_h / meta_w
                } else {
                    meta_h
                },
            );
            let (w, h) = compute_replaced_size(st, nw, nh, avail_w, avail_h);
            Some((BoxKind::Video { node: id, #[cfg(test)] src, poster, controls }, w, h))
        }
        "audio" => {
            #[cfg(test)]
            let src = media_src(doc, id);
            let (w, h) = compute_replaced_size(st, 300.0, 40.0, avail_w, avail_h);
            Some((BoxKind::Audio { node: id, #[cfg(test)] src }, w, h))
        }
        "canvas" => {
            let (nw, nh) = canvas_intrinsic_size(doc, id);
            let (w, h) = compute_replaced_size(st, nw, nh, avail_w, avail_h);
            Some((BoxKind::Canvas { node: id }, w, h))
        }
        "iframe" => {
            let e = doc.elem(id)?;
            let nw = e.get_attr("width").and_then(parse_attr_len).unwrap_or(300.0);
            let nh = e.get_attr("height").and_then(parse_attr_len).unwrap_or(150.0);
            let (w, h) = compute_replaced_size(st, nw, nh, avail_w, avail_h);
            Some((BoxKind::Iframe { node: id }, w, h))
        }
        _ => None,
    }
}

fn compute_img_size(
    st: &ComputedStyle,
    src: &str,
    density: f32,
    avail_w: f32,
    avail_h: Option<f32>,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> (f32, f32) {
    let inv_d = if density.is_finite() && density > 1.0 { 1.0 / density } else { 1.0 };
    let nat = img_sizes
        .get(src)
        .copied()
        .filter(|&(iw, ih)| iw > 0 && ih > 0)
        .map(|(iw, ih)| (iw as f32 * inv_d, ih as f32 * inv_d));
    let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let pad_y = st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    let css_ar = st.aspect_ratio.filter(|&r| r.is_finite() && r > 0.0);
    let w_opt = resolve_opt_len_calc(st.width, st.width_calc(), Some(avail_w))
        .map(|v| to_content_dim(v, pad_x, st.box_sizing_border));
    let h_opt = resolve_opt_len_calc(st.height, st.height_calc(), avail_h)
        .map(|v| to_content_dim(v, pad_y, st.box_sizing_border));
    let (mut w, mut h) = match (w_opt, h_opt) {
        (Some(ew), Some(eh)) => (ew, eh),
        (Some(ew), None) => {
            if let Some(r) = css_ar {
                let ch = if st.box_sizing_border { ((ew + pad_x) / r - pad_y).max(0.0) } else { ew / r };
                (ew, ch)
            } else {
                match nat {
                    Some((nw, nh)) => (ew, ew * nh / nw),
                    None => (ew, 80.0),
                }
            }
        }
        (None, Some(eh)) => {
            if let Some(r) = css_ar {
                let cw = if st.box_sizing_border { ((eh + pad_y) * r - pad_x).max(0.0) } else { eh * r };
                (cw, eh)
            } else {
                match nat {
                    Some((nw, nh)) => (eh * nw / nh, eh),
                    None => (120.0, eh),
                }
            }
        }
        (None, None) => {
            let (dw, dh) = nat.unwrap_or((120.0, 80.0));
            if let Some(r) = css_ar {
                let ch = if st.box_sizing_border { ((dw + pad_x) / r - pad_y).max(0.0) } else { dw / r };
                (dw, ch)
            } else {
                (dw, dh)
            }
        }
    };
    if let Some(mw) = resolve_opt_len_calc(st.max_width, st.max_width_calc(), Some(avail_w))
        .map(|v| to_content_dim(v, pad_x, st.box_sizing_border))
    {
        if w > mw && w > 0.0 {
            let ratio = mw / w;
            w = mw;
            if h_opt.is_none() {
                h *= ratio;
            }
        }
    }
    if let Some(mn) = resolve_opt_len_calc(st.min_width, st.min_width_calc(), Some(avail_w))
        .map(|v| to_content_dim(v, pad_x, st.box_sizing_border))
    {
        if w < mn {
            if h_opt.is_none() && w > 0.0 {
                h *= mn / w;
            }
            w = mn;
        }
    }
    if let Some(mh) = resolve_opt_len_calc(st.max_height, st.max_height_calc(), avail_h)
        .map(|v| to_content_dim(v, pad_y, st.box_sizing_border))
    {
        if h > mh && h > 0.0 {
            let ratio = mh / h;
            h = mh;
            if w_opt.is_none() {
                w *= ratio;
            }
        }
    }
    if let Some(mnh) = resolve_opt_len_calc(st.min_height, st.min_height_calc(), avail_h)
        .map(|v| to_content_dim(v, pad_y, st.box_sizing_border))
    {
        if h < mnh {
            if w_opt.is_none() && h > 0.0 {
                w *= mnh / h;
            }
            h = mnh;
        }
    }
    (w.max(0.0), h.max(0.0))
}

fn pseudo_has_box(pst: &ComputedStyle) -> bool {
    pst.background.is_visible()
        || !matches!(pst.background_image(), BackgroundImage::None)
        || pst.border_width.top > 0.0
        || pst.border_width.right > 0.0
        || pst.border_width.bottom > 0.0
        || pst.border_width.left > 0.0
        || !matches!(pst.width, SizeVal::Auto)
        || !matches!(pst.height, SizeVal::Auto)
        || pst.width_calc().is_some()
        || pst.height_calc().is_some()
}

fn pseudo_is_box(pst: &ComputedStyle, ptext: &str) -> bool {
    pst.display != Display::Inline || ptext.is_empty() || pseudo_has_box(pst)
}

fn pseudo_visible_content(pst: &ComputedStyle) -> Option<&str> {
    let s = pst.content()?;
    if pst.display == Display::None {
        return None;
    }
    if !s.is_empty() || pseudo_has_box(pst) {
        Some(s)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_pseudo_out_of_flow(
    host: NodeId,
    pst: &ComputedStyle,
    ptext: &str,
    parent_cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    metrics: &dyn TextMetrics,
) -> LayoutBox {
    let cb = if pst.position == Position::Fixed { vp } else { parent_cb };
    let pst_pad = with_resolved_padding(pst, cb.w);
    let pst = pst_pad.as_ref();
    let left_o = resolve_opt_len_calc(pst.left, pst.left_calc(), Some(cb.w));
    let right_o = resolve_opt_len_calc(pst.right, pst.right_calc(), Some(cb.w));
    let top_o = resolve_opt_len_calc(pst.top, pst.top_calc(), Some(cb.h));
    let bottom_o = resolve_opt_len_calc(pst.bottom, pst.bottom_calc(), Some(cb.h));
    let avail_w = match (pst.width_calc().is_none(), pst.width, left_o, right_o) {
        (true, SizeVal::Auto, Some(l), Some(r)) => (cb.w - l - r).max(0.0),
        _ => cb.w,
    };
    let mut pb = build_pseudo_box(host, pst, ptext, 0.0, 0.0, avail_w, Some(cb.h), link_href, link_node, metrics);
    let target_x = if let Some(l) = left_o {
        cb.x + l + pst.margin.left
    } else if let Some(r) = right_o {
        cb.x + cb.w - r - pb.rect.w - pst.margin.right
    } else {
        cb.x + pst.margin.left
    };
    let target_y = if let Some(t) = top_o {
        cb.y + t + pst.margin.top
    } else if let Some(bt) = bottom_o {
        cb.y + cb.h - bt - pb.rect.h - pst.margin.bottom
    } else {
        cb.y + pst.margin.top
    };
    let (dx, dy) = (target_x - pb.rect.x, target_y - pb.rect.y);
    shift_box(&mut pb, dx, dy);
    pb
}

fn build_pseudo_box(
    host: NodeId,
    pst: &ComputedStyle,
    text: &str,
    x: f32,
    y: f32,
    avail_w: f32,
    avail_h: Option<f32>,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    metrics: &dyn TextMetrics,
) -> LayoutBox {
    let pst_pad = with_resolved_padding(pst, avail_w);
    let pst = pst_pad.as_ref();
    let pad_x = pst.padding.left + pst.padding.right + pst.border_width.left + pst.border_width.right;
    let pad_y = pst.padding.top + pst.padding.bottom + pst.border_width.top + pst.border_width.bottom;
    let lh = pst.font_size * pst.line_height;
    let (tw, _) = metrics.measure(
        text,
        pst.font_size,
        pst.font_weight,
        pst.font_italic,
        pst.font_mono,
        &pst.font_family,
    );
    let is_block = !pst.display.is_inline_level();
    let box_w = if pst.width_calc().is_some() || !matches!(pst.width, SizeVal::Auto) || is_block {
        resolve_width(avail_w, pst)
    } else {
        tw + pad_x
    };
    let box_h = if let Some(eh) = resolve_opt_len_calc(pst.height, pst.height_calc(), avail_h) {
        if pst.box_sizing_border { eh } else { eh + pad_y }
    } else {
        (if text.is_empty() { 0.0 } else { lh }) + pad_y
    };
    let bx = x + pst.margin.left;
    let by = y + pst.margin.top;
    let mut b = LayoutBox::leaf(
        host,
        RectF { x: bx, y: by, w: box_w.max(0.0), h: box_h.max(0.0) },
        Rc::new(pst.clone()),
        BoxKind::Container,
    );
    if !text.is_empty() {
        b.children.push(LayoutBox::leaf(
            host,
            RectF {
                x: bx + pst.border_width.left + pst.padding.left,
                y: by + pst.border_width.top + pst.padding.top,
                w: tw,
                h: lh,
            },
            Rc::new(ComputedStyle::inherit_from(pst)),
            BoxKind::TextRun {
                text: text.to_string(),
                link_href: link_href.map(String::from),
                link_node,
            },
        ));
    }
    b
}

fn subtree_max_extent(b: &LayoutBox, origin_x: f32, origin_y: f32, max_r: &mut f32, max_b: &mut f32) {
    if b.style.position == Position::Fixed {
        return;
    }
    let rr = b.rect.x + b.rect.w - origin_x;
    let rb = b.rect.y + b.rect.h - origin_y;
    if rr > *max_r {
        *max_r = rr;
    }
    if rb > *max_b {
        *max_b = rb;
    }
    if !b.style.clips_overflow() {
        for c in &b.children {
            subtree_max_extent(c, origin_x, origin_y, max_r, max_b);
        }
    }
}

#[inline(never)]
fn push_boxed_box(dst: &mut Vec<LayoutBox>, b: Box<LayoutBox>) {
    dst.push(*b);
}

#[inline(never)]
fn make_boxed_leaf(node: NodeId, rect: RectF, style: &ComputedStyle, kind: BoxKind) -> Box<LayoutBox> {
    Box::new(LayoutBox::leaf(node, rect, Rc::new(style.clone()), kind))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_boxed_container(
    id: NodeId,
    st: &ComputedStyle,
    final_rect: RectF,
    containing_cb: RectF,
    avail_w: f32,
    avail_h: Option<f32>,
    scroll_content_w: f32,
    scroll_content_h: f32,
    scroll_x: f32,
    scroll_y: f32,
    children: Vec<LayoutBox>,
) -> Box<LayoutBox> {
    let mut result = Box::new(LayoutBox {
        node: id,
        rect: final_rect,
        style: Rc::new(st.clone()),
        kind: BoxKind::Container,
        sticky_bounds: (st.position == Position::Sticky).then_some(containing_cb),
        has_special_desc: false,
        scroll_content_w,
        scroll_content_h,
        scroll_x,
        scroll_y,
        children,
    });
    if st.position == Position::Relative {
        let dx = resolve_opt_len_calc(st.left, st.left_calc(), Some(avail_w))
            .or_else(|| resolve_opt_len_calc(st.right, st.right_calc(), Some(avail_w)).map(|r| -r))
            .unwrap_or(0.0);
        let dy = resolve_opt_len_calc(st.top, st.top_calc(), avail_h)
            .or_else(|| resolve_opt_len_calc(st.bottom, st.bottom_calc(), avail_h).map(|b| -b))
            .unwrap_or(0.0);
        if dx != 0.0 || dy != 0.0 {
            shift_box(&mut result, dx, dy);
        }
    }
    result
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn try_layout_leaf_block(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    elem_tag: &str,
    x: f32,
    bx: f32,
    by: f32,
    avail_w: f32,
    avail_h: Option<f32>,
    pad_x: f32,
    pad_y: f32,
    containing_cb: RectF,
    cur_href: Option<&str>,
    cur_link: Option<NodeId>,
    ctx: &BuildCtx<'_>,
) -> Option<Box<LayoutBox>> {
    if elem_tag == "img" {
        let e = doc.elem(id).unwrap();
        let (src, density) = doc
            .effective_img_src_with_density(id, 1.0)
            .unwrap_or_else(|| (String::new(), 1.0));
        let alt = e.get_attr("alt").unwrap_or("").to_string();
        let (iw, ih) = compute_img_size(st, &src, density, avail_w, avail_h, ctx.img_sizes);
        let full_w = iw + pad_x;
        let full_h = ih + pad_y;
        let ix = if st.margin_auto_left && st.margin_auto_right && full_w < avail_w {
            x + (avail_w - full_w) * 0.5
        } else if st.margin_auto_left && full_w < avail_w {
            x + (avail_w - full_w) - st.margin.right
        } else {
            x + st.margin.left
        };
        return Some(Box::new(LayoutBox::leaf(
            id,
            RectF { x: ix, y: by, w: full_w, h: full_h },
            Rc::new(st.clone()),
            BoxKind::Image {
                src,
                alt,
                link_href: cur_href.map(String::from),
                link_node: cur_link,
            },
        )));
    }

    if let Some((kind, rw, rh)) =
        replaced_kind_and_size(doc, styles, id, st, elem_tag, avail_w, avail_h, cur_href, cur_link, ctx.video_sizes)
    {
        let full_w = rw + pad_x;
        let full_h = rh + pad_y;
        let ix = if st.margin_auto_left && st.margin_auto_right && full_w < avail_w {
            x + (avail_w - full_w) * 0.5
        } else if st.margin_auto_left && full_w < avail_w {
            x + (avail_w - full_w) - st.margin.right
        } else {
            x + st.margin.left
        };
        return Some(Box::new(LayoutBox::leaf(id, RectF { x: ix, y: by, w: full_w, h: full_h }, Rc::new(st.clone()), kind)));
    }

    if matches!(elem_tag, "input" | "textarea" | "select")
        || (elem_tag == "button" && !button_is_container(doc, styles, id, st))
    {
        if let Some(e) = doc.elem(id) {
            let form_cb = RectF {
                x: containing_cb.x,
                y: containing_cb.y,
                w: avail_w,
                h: avail_h.unwrap_or(containing_cb.h),
            };
            let Some(mut fb) = build_form_control_box(doc, id, e, st, form_cb, ctx) else {
                return Some(Box::new(LayoutBox::leaf(
                    id,
                    RectF { x: bx, y: by, w: 0.0, h: 0.0 },
                    Rc::new(ComputedStyle::default()),
                    BoxKind::Container,
                )));
            };
            let ix = if st.margin_auto_left && st.margin_auto_right && fb.rect.w < avail_w {
                x + (avail_w - fb.rect.w) * 0.5
            } else if st.margin_auto_left && fb.rect.w < avail_w {
                x + (avail_w - fb.rect.w) - st.margin.right
            } else {
                x + st.margin.left
            };
            fb.rect.x = ix;
            fb.rect.y = by;
            return Some(Box::new(fb));
        }
    }
    None
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn push_pseudo_in_block(
    id: NodeId,
    pst: &ComputedStyle,
    ptext: &str,
    inner_x: f32,
    cur_y: &mut f32,
    prev_mb: Option<&mut f32>,
    inner_w: f32,
    my_avail_h: Option<f32>,
    cur_href: Option<&str>,
    cur_link: Option<NodeId>,
    metrics: &dyn TextMetrics,
    inline_run: &mut Vec<InlineItem>,
    children: &mut Vec<LayoutBox>,
) {
    if !pseudo_is_box(pst, ptext) {
        inline_run.push(InlineItem::Text {
            node: id,
            text: ptext.to_string(),
            style: Rc::new(ComputedStyle::inherit_from(pst)),
            link_href: cur_href.map(String::from),
            link_node: cur_link,
        });
    } else if pst.display.is_inline_level() {
        let pb = build_pseudo_box(id, pst, ptext, 0.0, 0.0, inner_w, my_avail_h, cur_href, cur_link, metrics);
        inline_run.push(InlineItem::Leaf(pb));
    } else {
        let pb = build_pseudo_box(id, pst, ptext, inner_x, *cur_y, inner_w, my_avail_h, cur_href, cur_link, metrics);
        if let Some(pmb) = prev_mb {
            *pmb = pst.margin.bottom;
        }
        *cur_y = pb.rect.y + pb.rect.h + pst.margin.bottom;
        children.push(pb);
    }
}

#[inline(never)]
fn push_list_item_bullet(cbox: &mut LayoutBox, cid: NodeId, cst: &ComputedStyle) {
    if cst.list_style_none {
        return;
    }
    let bullet_y = cbox.rect.y + cbox.style.padding.top;
    cbox.children.insert(
        0,
        LayoutBox::leaf(
            cid,
            RectF { x: cbox.rect.x - 16.0, y: bullet_y, w: 12.0, h: cst.font_size * cst.line_height },
            Rc::new(ComputedStyle::inherit_from(cst)),
            BoxKind::TextRun { text: "•".into(), link_href: None, link_node: None },
        ),
    );
}

#[inline(never)]
fn layout_deferred_pseudo_abs(
    deferred_pseudo_abs: Vec<(NodeId, &ComputedStyle, &str, Option<&str>, Option<NodeId>)>,
    resolved_cb: RectF,
    resolved_vp: RectF,
    metrics: &dyn TextMetrics,
    children: &mut Vec<LayoutBox>,
) {
    for (host, pst, ptext, phref, plink) in deferred_pseudo_abs {
        let oop = layout_pseudo_out_of_flow(host, pst, ptext, resolved_cb, resolved_vp, phref, plink, metrics);
        children.push(oop);
    }
}

#[derive(Clone, Copy)]
struct BlockFlowCtx<'a, 'b> {
    inner_x: f32,
    inner_w: f32,
    my_avail_h: Option<f32>,
    text_align: TextAlign,
    max_lines: Option<usize>,
    child_cb: RectF,
    child_vp: RectF,
    ctx: &'b BuildCtx<'a>,
}

struct BlockFlowState<'a, 'h> {
    cur_y: f32,
    prev_mb: f32,
    lines_emitted: usize,
    inline_run: Vec<InlineItem>,
    floats: Vec<FloatRect>,
    children: Vec<LayoutBox>,
    deferred_abs: Vec<(NodeId, Option<&'h str>, Option<NodeId>)>,
    deferred_pseudo_abs: Vec<(NodeId, &'a ComputedStyle, &'a str, Option<&'h str>, Option<NodeId>)>,
}

fn flush_block_inlines(flow: &BlockFlowCtx<'_, '_>, state: &mut BlockFlowState<'_, '_>) {
    if state.inline_run.is_empty() {
        return;
    }
    let rem_lines = flow.max_lines.map(|m| m.saturating_sub(state.lines_emitted));
    if rem_lines == Some(0) {
        state.inline_run.clear();
        return;
    }
    let (h, used_lines) = wrap_inline_items(
        &state.inline_run,
        flow.inner_x,
        state.cur_y,
        flow.inner_w,
        &state.floats,
        flow.text_align,
        rem_lines,
        flow.ctx.metrics,
        &mut state.children,
    );
    state.cur_y += h;
    state.lines_emitted += used_lines;
    state.prev_mb = 0.0;
    state.inline_run.clear();
}

#[allow(clippy::too_many_arguments)]
fn layout_block_flow_children<'a, 'h>(
    doc: &'h Document,
    styles: &[Rc<ComputedStyle>],
    container_id: NodeId,
    container_st: &ComputedStyle,
    cur_href: Option<&'h str>,
    cur_link: Option<NodeId>,
    flow: &BlockFlowCtx<'a, '_>,
    state: &mut BlockFlowState<'a, 'h>,
    depth: usize,
    split_depth: u8,
) {
    let child_ids = layout_children(doc, styles, container_id);
    for cid in child_ids {
        match &doc.nodes[cid.0].kind {
            NodeKind::Comment(_) | NodeKind::Fragment | NodeKind::ShadowRoot { .. } => continue,
            NodeKind::Text(txt) => {
                let tst = text_node_style(doc, styles, cid, container_st);
                let (thref, tlink) = if let Some((h, n)) = contents_ancestor_link(doc, styles, cid) {
                    (Some(h), Some(n))
                } else {
                    (cur_href, cur_link)
                };
                let s = normalize_ws(txt, tst.white_space);
                let skip_leading_space = !tst.white_space.preserves_spaces()
                    && s == " "
                    && state.inline_run.is_empty();
                if !s.is_empty() && !skip_leading_space {
                    state.inline_run.push(InlineItem::Text {
                        node: cid,
                        text: s,
                        style: tst,
                        link_href: thref.map(String::from),
                        link_node: tlink,
                    });
                }
            }
            NodeKind::Element(e) => {
                let cst_cow = resolve_child_style(doc, styles, cid, container_st, flow.ctx);
                let cst = cst_cow.as_ref();
                if cst.display == Display::None {
                    continue;
                }
                if matches!(cst.position, Position::Absolute | Position::Fixed) {
                    state.deferred_abs.push((cid, cur_href, cur_link));
                    continue;
                }
                if cst.float != Float::None {
                    flush_block_inlines(flow, state);
                    let cst_pad = with_resolved_padding(cst, flow.inner_w);
                    let cst = cst_pad.as_ref();
                    let ml = if cst.margin_auto_left { 0.0 } else { cst.margin.left };
                    let mr = if cst.margin_auto_right { 0.0 } else { cst.margin.right };
                    let mt = cst.margin.top;
                    let mb = cst.margin.bottom;
                    let avail_box_w = (flow.inner_w - ml - mr).max(0.0);
                    let pad_x = cst.padding.left
                        + cst.padding.right
                        + cst.border_width.left
                        + cst.border_width.right;
                    let is_auto_w = cst.width_calc().is_none() && matches!(cst.width, SizeVal::Auto);

                    let place_float = |floats: &[FloatRect], cur_y: f32, outer_w: f32| -> (f32, f32) {
                        let mut fy = if cst.clear != Clear::None {
                            clear_y(floats, cur_y, cst.clear)
                        } else {
                            cur_y
                        };
                        for f in floats {
                            fy = fy.max(f.y);
                        }
                        let mut outer_x = if cst.float == Float::Left {
                            flow.inner_x
                        } else {
                            flow.inner_x + flow.inner_w - outer_w
                        };
                        for _ in 0..32 {
                            let (lx, lw, overlapped) =
                                float_span_at(floats, fy, flow.inner_x, flow.inner_w);
                            if outer_w <= lw + 0.5 || !overlapped {
                                outer_x = if cst.float == Float::Left {
                                    lx
                                } else {
                                    lx + lw - outer_w
                                };
                                break;
                            }
                            let next_y = floats
                                .iter()
                                .filter(|f| f.y + f.h > fy)
                                .map(|f| f.y + f.h)
                                .fold(f32::INFINITY, f32::min);
                            if next_y.is_finite() && next_y > fy {
                                fy = next_y;
                            } else {
                                outer_x = if cst.float == Float::Left {
                                    flow.inner_x
                                } else {
                                    flow.inner_x + flow.inner_w - outer_w
                                };
                                break;
                            }
                        }
                        (outer_x, fy)
                    };

                    let fbox = if is_auto_w && cst.display == Display::Table {
                        let mut float_tmp = cst.clone();
                        float_tmp.margin_auto_left = false;
                        float_tmp.margin_auto_right = false;
                        float_tmp.margin.left = 0.0;
                        float_tmp.margin.right = 0.0;
                        float_tmp.margin.top = 0.0;
                        float_tmp.margin.bottom = 0.0;
                        let mut tb = layout_block(
                            doc,
                            styles,
                            cid,
                            &float_tmp,
                            0.0,
                            0.0,
                            avail_box_w,
                            flow.my_avail_h,
                            flow.child_cb,
                            flow.child_vp,
                            cur_href,
                            cur_link,
                            flow.ctx,
                            depth + 1,
                        );
                        tb.style = Rc::new(cst.clone());
                        let outer_w = (tb.rect.w + ml + mr).max(0.0);
                        let (outer_x, fy) = place_float(&state.floats, state.cur_y, outer_w);
                        let dx = (outer_x + ml) - tb.rect.x;
                        let dy = (fy + mt) - tb.rect.y;
                        shift_box(&mut tb, dx, dy);
                        tb
                    } else {
                        let est_w = if is_auto_w {
                            let pref_w = intrinsic_width_inner(
                                doc,
                                styles,
                                cid,
                                cst_cow.owned_override(),
                                flow.ctx,
                                flow.inner_w,
                                depth + 1,
                            )
                            .0;
                            let min_w = min_content_width(
                                doc,
                                styles,
                                cid,
                                cst_cow.owned_override(),
                                flow.ctx,
                                flow.inner_w,
                                depth + 1,
                            );
                            let stf_w = pref_w.min(avail_box_w.max(min_w));
                            clamp_box_width(stf_w, flow.inner_w, cst).max(pad_x)
                        } else {
                            resolve_width(flow.inner_w, cst).max(pad_x)
                        };
                        let outer_w = (est_w + ml + mr).max(0.0);
                        let (outer_x, fy) = place_float(&state.floats, state.cur_y, outer_w);
                        let mut float_tmp = cst.clone();
                        float_tmp.width = SizeVal::Px(if cst.box_sizing_border {
                            est_w.max(pad_x)
                        } else {
                            (est_w - pad_x).max(0.0)
                        });
                        if let Some(r) = float_tmp.rare.as_deref_mut() { r.width_calc = None; }
                        float_tmp.margin_auto_left = false;
                        float_tmp.margin_auto_right = false;
                        float_tmp.margin.left = ml;
                        float_tmp.margin.right = mr;
                        let mut fb = layout_block(
                            doc,
                            styles,
                            cid,
                            &float_tmp,
                            outer_x,
                            fy,
                            flow.inner_w,
                            flow.my_avail_h,
                            flow.child_cb,
                            flow.child_vp,
                            cur_href,
                            cur_link,
                            flow.ctx,
                            depth + 1,
                        );
                        fb.style = Rc::new(cst.clone());
                        if cst.float == Float::Right && (fb.rect.w - est_w).abs() > 0.5 {
                            let dx = est_w - fb.rect.w;
                            shift_box(&mut fb, dx, 0.0);
                        }
                        fb
                    };
                    let frect_x = fbox.rect.x - ml;
                    let frect_y = fbox.rect.y - mt;
                    let frect_w = (fbox.rect.w + ml + mr).max(0.0);
                    let frect_h = (fbox.rect.h + mt + mb).max(0.0);
                    state.floats.push(FloatRect {
                        x: frect_x,
                        y: frect_y,
                        w: frect_w,
                        h: frect_h,
                        side: cst.float,
                    });
                    push_boxed_box(&mut state.children, fbox);
                    continue;
                }
                if cst.clear != Clear::None {
                    flush_block_inlines(flow, state);
                    state.cur_y = clear_y(&state.floats, state.cur_y, cst.clear);
                    state.prev_mb = 0.0;
                }
                if e.tag == "br" {
                    state.inline_run.push(InlineItem::Break { line_h: container_st.font_size * container_st.line_height });
                    continue;
                }
                if depth < MAX_LAYOUT_DEPTH
                    && split_depth < MAX_INLINE_SPLIT_DEPTH
                    && is_splittable_inline(doc, styles, cid)
                    && inline_contains_block_or_oof(doc, cid, styles, 0)
                {
                    let own_link = if e.tag == "a" {
                        e.get_attr("href").map(|h| (h, cid))
                    } else {
                        None
                    }
                    .or_else(|| contents_ancestor_link(doc, styles, cid));
                    let sub_href = own_link.map(|(h, _)| h).or(cur_href);
                    let sub_link = own_link.map(|(_, n)| n).or(cur_link);
                    let inline_est_cb = cst.position != Position::Static || establishes_fixed_cb(cst);
                    let start_y = state.cur_y;
                    let start_children_len = state.children.len();
                    let start_abs_len = state.deferred_abs.len();
                    let start_pabs_len = state.deferred_pseudo_abs.len();

                    let sub_before = flow
                        .ctx
                        .pseudos
                        .and_then(|p| p.before.get(&cid))
                        .and_then(|pst| pseudo_visible_content(pst).map(|s| (pst.as_ref(), s)))
                        .and_then(|(pst, s)| {
                            if matches!(pst.position, Position::Absolute | Position::Fixed) {
                                state.deferred_pseudo_abs.push((cid, pst, s, sub_href, sub_link));
                                None
                            } else {
                                Some((pst, s))
                            }
                        });
                    let sub_after = flow
                        .ctx
                        .pseudos
                        .and_then(|p| p.after.get(&cid))
                        .and_then(|pst| pseudo_visible_content(pst).map(|s| (pst.as_ref(), s)))
                        .and_then(|(pst, s)| {
                            if matches!(pst.position, Position::Absolute | Position::Fixed) {
                                state.deferred_pseudo_abs.push((cid, pst, s, sub_href, sub_link));
                                None
                            } else {
                                Some((pst, s))
                            }
                        });

                    if let Some((pst, ptext)) = sub_before {
                        if pseudo_is_box(pst, ptext) && !pst.display.is_inline_level() {
                            flush_block_inlines(flow, state);
                        }
                        push_pseudo_in_block(
                            cid, pst, ptext, flow.inner_x, &mut state.cur_y, Some(&mut state.prev_mb),
                            flow.inner_w, flow.my_avail_h, sub_href, sub_link, flow.ctx.metrics,
                            &mut state.inline_run, &mut state.children,
                        );
                    }

                    let est_inline_cb = RectF {
                        x: flow.inner_x,
                        y: start_y,
                        w: flow.inner_w,
                        h: flow.my_avail_h.unwrap_or(0.0),
                    };
                    let sub_flow = if inline_est_cb {
                        BlockFlowCtx {
                            child_cb: est_inline_cb,
                            child_vp: if establishes_fixed_cb(cst) { est_inline_cb } else { flow.child_vp },
                            ..*flow
                        }
                    } else {
                        *flow
                    };

                    layout_block_flow_children(
                        doc, styles, cid, cst, sub_href, sub_link, &sub_flow, state, depth + 1, split_depth + 1,
                    );

                    if let Some((pst, ptext)) = sub_after {
                        if pseudo_is_box(pst, ptext) && !pst.display.is_inline_level() {
                            flush_block_inlines(flow, state);
                        }
                        push_pseudo_in_block(
                            cid, pst, ptext, flow.inner_x, &mut state.cur_y, None,
                            flow.inner_w, flow.my_avail_h, sub_href, sub_link, flow.ctx.metrics,
                            &mut state.inline_run, &mut state.children,
                        );
                    }

                    if inline_est_cb
                        && (state.deferred_abs.len() > start_abs_len
                            || state.deferred_pseudo_abs.len() > start_pabs_len)
                    {
                        let mut inline_cb = if state.children.len() > start_children_len {
                            let mut min_x = f32::INFINITY;
                            let mut min_y = f32::INFINITY;
                            let mut max_r = f32::NEG_INFINITY;
                            let mut max_b = f32::NEG_INFINITY;
                            for ch in &state.children[start_children_len..] {
                                min_x = min_x.min(ch.rect.x);
                                min_y = min_y.min(ch.rect.y);
                                max_r = max_r.max(ch.rect.x + ch.rect.w);
                                max_b = max_b.max(ch.rect.y + ch.rect.h);
                            }
                            RectF {
                                x: min_x,
                                y: min_y,
                                w: (max_r - min_x).max(0.0),
                                h: (max_b - min_y).max(0.0),
                            }
                        } else {
                            RectF {
                                x: flow.inner_x,
                                y: start_y,
                                w: flow.inner_w,
                                h: (state.cur_y - start_y).max(cst.font_size * cst.line_height),
                            }
                        };
                        if cst.position == Position::Relative {
                            let dx = resolve_opt_len_calc(cst.left, cst.left_calc(), Some(flow.inner_w))
                                .or_else(|| resolve_opt_len_calc(cst.right, cst.right_calc(), Some(flow.inner_w)).map(|r| -r))
                                .unwrap_or(0.0);
                            let dy = resolve_opt_len_calc(cst.top, cst.top_calc(), flow.my_avail_h)
                                .or_else(|| resolve_opt_len_calc(cst.bottom, cst.bottom_calc(), flow.my_avail_h).map(|b| -b))
                                .unwrap_or(0.0);
                            inline_cb.x += dx;
                            inline_cb.y += dy;
                        }
                        let inline_vp = if establishes_fixed_cb(cst) { inline_cb } else { flow.child_vp };
                        let local_pabs: Vec<_> = state.deferred_pseudo_abs.drain(start_pabs_len..).collect();
                        for (host, pst, ptext, phref, plink) in local_pabs {
                            let oop = layout_pseudo_out_of_flow(host, pst, ptext, inline_cb, inline_vp, phref, plink, flow.ctx.metrics);
                            state.children.push(oop);
                        }
                        let local_abs: Vec<_> = state.deferred_abs.drain(start_abs_len..).collect();
                        for (abs_id, ahref, alink) in local_abs {
                            let ast = resolve_child_style(doc, styles, abs_id, cst, flow.ctx);
                            let oop = layout_out_of_flow(doc, styles, abs_id, ast.as_ref(), inline_cb, inline_vp, ahref, alink, flow.ctx, depth + 1);
                            state.children.push(oop);
                        }
                    }
                    continue;
                }
                if is_control_or_inline(e.tag.as_str(), cst.display) {
                    collect_inline_elem(
                        doc, styles, cid, cst, flow.inner_w, flow.my_avail_h, flow.child_cb, flow.child_vp, cur_href, cur_link, flow.ctx, &mut state.inline_run, depth + 1,
                    );
                } else {
                    flush_block_inlines(flow, state);
                    let combined = if state.prev_mb >= 0.0 && cst.margin.top >= 0.0 {
                        state.prev_mb.max(cst.margin.top)
                    } else if state.prev_mb <= 0.0 && cst.margin.top <= 0.0 {
                        state.prev_mb.min(cst.margin.top)
                    } else {
                        state.prev_mb + cst.margin.top
                    };
                    state.cur_y += combined - state.prev_mb - cst.margin.top;
                    let mut child_x = flow.inner_x;
                    let mut child_w = flow.inner_w;
                    let mut cbox = if !state.floats.is_empty() {
                        if creates_bfc(cst) {
                            let (mut lx, mut lw, _) = float_span_at(&state.floats, state.cur_y, flow.inner_x, flow.inner_w);
                            if lw < flow.inner_w - 0.5 {
                                let need_w = resolve_opt_len_calc(cst.width, cst.width_calc(), Some(flow.inner_w))
                                    .unwrap_or_else(|| min_content_width(doc, styles, cid, Some(cst), flow.ctx, flow.inner_w, depth + 1));
                                if need_w + cst.margin.left + cst.margin.right > lw + 0.5 {
                                    let next_y = clear_y(&state.floats, state.cur_y, Clear::Both);
                                    if next_y > state.cur_y {
                                        state.cur_y = next_y;
                                        let span = float_span_at(&state.floats, state.cur_y, flow.inner_x, flow.inner_w);
                                        lx = span.0;
                                        lw = span.1;
                                    }
                                }
                            }
                            child_x = lx;
                            child_w = lw;
                            let saved = std::mem::take(&mut *flow.ctx.active_floats.borrow_mut());
                            let b = layout_block(
                                doc, styles, cid, cst, child_x, state.cur_y, child_w, flow.my_avail_h, flow.child_cb, flow.child_vp,
                                cur_href, cur_link, flow.ctx, depth + 1,
                            );
                            *flow.ctx.active_floats.borrow_mut() = saved;
                            b
                        } else {
                            let prev_len = state.floats.len();
                            let saved = std::mem::replace(&mut *flow.ctx.active_floats.borrow_mut(), state.floats.clone());
                            let b = layout_block(
                                doc, styles, cid, cst, child_x, state.cur_y, child_w, flow.my_avail_h, flow.child_cb, flow.child_vp,
                                cur_href, cur_link, flow.ctx, depth + 1,
                            );
                            let after = std::mem::replace(&mut *flow.ctx.active_floats.borrow_mut(), saved);
                            if after.len() > prev_len {
                                state.floats.extend_from_slice(&after[prev_len..]);
                            }
                            b
                        }
                    } else {
                        layout_block(
                            doc, styles, cid, cst, child_x, state.cur_y, child_w, flow.my_avail_h, flow.child_cb, flow.child_vp,
                            cur_href, cur_link, flow.ctx, depth + 1,
                        )
                    };
                    if doc.elem(container_id).is_some_and(|pe| pe.tag == "center")
                        && cbox.rect.w < flow.inner_w
                        && (cst.margin_auto_left == cst.margin_auto_right)
                        && (cst.margin_auto_left
                            || (cst.margin.left == 0.0 && cst.margin.right == 0.0))
                    {
                        let delta =
                            (flow.inner_w - cbox.rect.w) * 0.5 - (cbox.rect.x - flow.inner_x);
                        if delta.abs() > 0.001 {
                            shift_box(&mut cbox, delta, 0.0);
                        }
                    }
                    if cst.display == Display::ListItem && !cst.list_style_none {
                        push_list_item_bullet(&mut cbox, cid, cst);
                    }
                    state.prev_mb = cst.margin.bottom;
                    state.cur_y = cbox.rect.y + cbox.rect.h + cst.margin.bottom;
                    push_boxed_box(&mut state.children, cbox);
                }
            }
            NodeKind::Document => {}
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn try_lookup_layout_cache(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    x: f32,
    y: f32,
    avail_w: f32,
    avail_h: Option<f32>,
    containing_cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
) -> (Option<LayoutConstraintKey>, Option<Box<LayoutBox>>) {
    let container_rules_active = ctx.has_active_container_rules()
        || (st.container_type != ContainerType::Normal && ctx.container_rules_enabled());
    let Some(lc_cell) = ctx.layout_cache.as_ref() else {
        return (None, None);
    };
    if container_rules_active {
        return (None, None);
    }
    let href_hash = link_href.map_or(0, |s| fnv_str(0xcbf2_9ce4_8422_2325u64, s));
    let key = LayoutConstraintKey {
        generation: doc.node_generation(id),
        avail_w_q: quantize_px(avail_w),
        avail_h_q: avail_h.map(quantize_px),
        cb_w_q: quantize_px(containing_cb.w),
        cb_h_q: quantize_px(containing_cb.h),
        vp_w_q: quantize_px(vp.w),
        vp_h_q: quantize_px(vp.h),
        link_node,
        link_href_hash: href_hash,
        has_pseudos: ctx.pseudos.is_some(),
        has_container_env: ctx.container_rules_enabled(),
        style_override_hash: style_override_fingerprint(styles, id, st),
    };
    if is_node_layout_clean(doc, id, ctx.has_shadow_roots) {
        let orig_x_q = quantize_px(x);
        let orig_y_q = quantize_px(y);
        let cb_x_q = quantize_px(containing_cb.x);
        let cb_y_q = quantize_px(containing_cb.y);
        let vp_x_q = quantize_px(vp.x);
        let vp_y_q = quantize_px(vp.y);
        let hit = {
            let mut lc = lc_cell.borrow_mut();
            let matched = lc.entries.get_mut(&id).and_then(|entry| {
                if entry.key != key {
                    return None;
                }
                if entry.origin_dependent
                    && (entry.origin_x_q != orig_x_q
                        || entry.origin_y_q != orig_y_q
                        || entry.cb_x_q != cb_x_q
                        || entry.cb_y_q != cb_y_q
                        || entry.vp_x_q != vp_x_q
                        || entry.vp_y_q != vp_y_q)
                {
                    return None;
                }
                if subtree_has_dirty_paint(&entry.boxed, doc) {
                    update_paint_styles_in_place(&mut entry.boxed, doc, styles, 1.0);
                }
                Some((
                    Box::new(entry.boxed.clone()),
                    entry.origin_x,
                    entry.origin_y,
                    entry.has_scrollable,
                ))
            });
            if matched.is_some() {
                lc.hits += 1;
            }
            matched
        };
        if let Some((mut cloned, cached_ox, cached_oy, has_scroll)) = hit {
            let dx = x - cached_ox;
            let dy = y - cached_oy;
            if dx != 0.0 || dy != 0.0 {
                shift_box(&mut cloned, dx, dy);
            }
            if has_scroll {
                refresh_box_scrolls(&mut cloned, ctx.box_scrolls);
            }
            return (Some(key), Some(cloned));
        }
    }
    lc_cell.borrow_mut().misses += 1;
    (Some(key), None)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn store_layout_cache(
    doc: &Document,
    id: NodeId,
    key: LayoutConstraintKey,
    x: f32,
    y: f32,
    containing_cb: RectF,
    vp: RectF,
    result: &LayoutBox,
    ctx: &BuildCtx<'_>,
) {
    let Some(lc_cell) = ctx.layout_cache.as_ref() else {
        return;
    };
    let Some((origin_dependent, has_scrollable, box_count)) = analyze_cached_box(result) else {
        let mut lc = lc_cell.borrow_mut();
        if let Some(old) = lc.entries.remove(&id) {
            lc.total_cached_boxes = lc.total_cached_boxes.saturating_sub(old.box_count);
        }
        return;
    };
    let mut lc = lc_cell.borrow_mut();
    let old_boxes = lc.entries.get(&id).map_or(0, |e| e.box_count);
    let projected = lc.total_cached_boxes.saturating_sub(old_boxes) + box_count;
    if (lc.entries.len() >= MAX_LAYOUT_CACHE_ENTRIES && old_boxes == 0)
        || projected > MAX_TOTAL_CACHED_BOXES
    {
        lc.entries
            .retain(|&nid, ent| doc.node_generation(nid) == ent.key.generation);
        lc.total_cached_boxes = lc.entries.values().map(|e| e.box_count).sum();
    }
    let old_boxes = lc.entries.get(&id).map_or(0, |e| e.box_count);
    let projected = lc.total_cached_boxes.saturating_sub(old_boxes) + box_count;
    if (lc.entries.len() < MAX_LAYOUT_CACHE_ENTRIES || old_boxes > 0)
        && projected <= MAX_TOTAL_CACHED_BOXES
    {
        lc.total_cached_boxes = projected;
        lc.entries.insert(
            id,
            CachedLayoutEntry {
                key,
                origin_x: x,
                origin_y: y,
                origin_x_q: quantize_px(x),
                origin_y_q: quantize_px(y),
                cb_x_q: quantize_px(containing_cb.x),
                cb_y_q: quantize_px(containing_cb.y),
                vp_x_q: quantize_px(vp.x),
                vp_y_q: quantize_px(vp.y),
                origin_dependent,
                has_scrollable,
                box_count,
                boxed: result.clone(),
            },
        );
    }
}

#[inline(never)]
fn try_push_container<'b, 'a>(
    st: &ComputedStyle,
    my_avail_h: Option<f32>,
    avail_h: Option<f32>,
    inner_w: f32,
    pad_y: f32,
    ctx: &'b BuildCtx<'a>,
) -> Option<ContainerPushGuard<'b>> {
    if st.container_type == ContainerType::Normal || !ctx.container_rules_enabled() {
        return None;
    }
    let container_h = if let Some(mut ch) = my_avail_h {
        if let Some(min_h) = resolve_opt_len_calc(st.min_height, st.min_height_calc(), avail_h) {
            let mh = if st.box_sizing_border { (min_h - pad_y).max(0.0) } else { min_h.max(0.0) };
            ch = ch.max(mh);
        }
        if let Some(max_h) = resolve_opt_len_calc(st.max_height, st.max_height_calc(), avail_h) {
            let mh = if st.box_sizing_border { (max_h - pad_y).max(0.0) } else { max_h.max(0.0) };
            ch = ch.min(mh);
        }
        ch
    } else if st.container_type == ContainerType::Size {
        if let Some(min_h) = resolve_opt_len_calc(st.min_height, st.min_height_calc(), avail_h) {
            let mh = if st.box_sizing_border { (min_h - pad_y).max(0.0) } else { min_h.max(0.0) };
            if let Some(max_h) = resolve_opt_len_calc(st.max_height, st.max_height_calc(), avail_h) {
                let xh = if st.box_sizing_border { (max_h - pad_y).max(0.0) } else { max_h.max(0.0) };
                mh.min(xh)
            } else {
                mh
            }
        } else {
            0.0
        }
    } else {
        0.0
    };
    ctx.active_containers.borrow_mut().push((
        st.container_name().map(str::to_owned),
        st.container_type,
        inner_w,
        container_h,
    ));
    Some(ContainerPushGuard { stack: &ctx.active_containers })
}

#[allow(clippy::too_many_arguments)]
fn layout_block<'a, 'h>(
    doc: &'h Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    x: f32,
    y: f32,
    avail_w: f32,
    avail_h: Option<f32>,
    containing_cb: RectF,
    vp: RectF,
    link_href: Option<&'h str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'a>,
    depth: usize,
) -> Box<LayoutBox> {
    if depth > MAX_LAYOUT_DEPTH {
        return make_boxed_leaf(id, RectF { x, y, w: 0.0, h: 0.0 }, st, BoxKind::Container);
    }
    let inherited_floats: Vec<FloatRect> = if !creates_bfc(st) {
        ctx.active_floats.borrow().clone()
    } else {
        Vec::new()
    };
    let inherited_float_count = inherited_floats.len();
    let cache_key = if ctx.layout_cache.is_some() && inherited_floats.is_empty() {
        let (key, hit) = try_lookup_layout_cache(
            doc,
            styles,
            id,
            st,
            x,
            y,
            avail_w,
            avail_h,
            containing_cb,
            vp,
            link_href,
            link_node,
            ctx,
        );
        if let Some(hit_box) = hit {
            return hit_box;
        }
        key
    } else {
        None
    };

    let st_pad = with_resolved_padding(st, avail_w);
    let st = st_pad.as_ref();
    let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let pad_y = st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    let css_ar = st.aspect_ratio.filter(|&r| r.is_finite() && r > 0.0);
    let explicit_raw_h = resolve_opt_len_calc(st.height, st.height_calc(), avail_h);
    let mut box_w = if let Some(r) = css_ar {
        if st.width_calc().is_none() && matches!(st.width, SizeVal::Auto) {
            if let Some(mut eh) = explicit_raw_h {
                if let Some(min_h) = resolve_opt_len_calc(st.min_height, st.min_height_calc(), avail_h) {
                    eh = eh.max(min_h);
                }
                if let Some(max_h) = resolve_opt_len_calc(st.max_height, st.max_height_calc(), avail_h) {
                    eh = eh.min(max_h);
                }
                let raw_w = if st.box_sizing_border {
                    (eh.max(0.0) * r).max(pad_x)
                } else {
                    eh.max(0.0) * r + pad_x
                };
                clamp_box_width(raw_w, avail_w, st)
            } else {
                resolve_width(avail_w, st)
            }
        } else {
            resolve_width(avail_w, st)
        }
    } else {
        resolve_width(avail_w, st)
    };
    let mut bx = if st.margin_auto_left && st.margin_auto_right && box_w < avail_w {
        x + (avail_w - box_w) * 0.5
    } else if st.margin_auto_left && box_w < avail_w {
        x + (avail_w - box_w) - st.margin.right
    } else {
        x + st.margin.left
    };
    let by = y + st.margin.top;
    let inner_x = bx + st.border_width.left + st.padding.left;
    let inner_y = by + st.border_width.top + st.padding.top;
    let inner_w = (box_w - pad_x).max(0.0);
    let explicit_avail_h = explicit_raw_h.map(|h| {
        if st.box_sizing_border {
            (h - pad_y).max(0.0)
        } else {
            h.max(0.0)
        }
    });
    let ar_content_h = if explicit_avail_h.is_none() {
        css_ar.map(|r| {
            if st.box_sizing_border {
                (box_w / r - pad_y).max(0.0)
            } else {
                (inner_w / r).max(0.0)
            }
        })
    } else {
        None
    };
    let my_avail_h = explicit_avail_h.or(ar_content_h);

    let elem_tag = doc.elem(id).map(|e| e.tag.as_str()).unwrap_or("");
    let own_link = doc
        .elem(id)
        .filter(|e| e.tag == "a")
        .and_then(|e| e.get_attr("href").map(|h| (h, id)))
        .or_else(|| contents_ancestor_link(doc, styles, id));
    let cur_href = own_link.map(|(h, _)| h).or(link_href);
    let cur_link = own_link.map(|(_, n)| n).or(link_node);

    if elem_tag == "hr" {
        let leaf = make_boxed_leaf(
            id,
            RectF { x: bx, y: by, w: box_w, h: 1.0_f32.max(st.border_width.top) },
            st,
            BoxKind::Hr,
        );
        if let Some(key) = cache_key {
            store_layout_cache(doc, id, key, x, y, containing_cb, vp, &leaf, ctx);
        }
        return leaf;
    }

    if let Some(leaf) = try_layout_leaf_block(
        doc, styles, id, st, elem_tag, x, bx, by, avail_w, avail_h, pad_x, pad_y, containing_cb, cur_href, cur_link, ctx,
    ) {
        if let Some(key) = cache_key {
            store_layout_cache(doc, id, key, x, y, containing_cb, vp, &leaf, ctx);
        }
        return leaf;
    }

    let _container_guard = try_push_container(st, my_avail_h, avail_h, inner_w, pad_y, ctx);

    let establishes_cb = st.position != Position::Static || establishes_fixed_cb(st);
    let est_cb_rect = RectF { x: bx, y: by, w: box_w, h: my_avail_h.unwrap_or(0.0) };
    let child_cb = if establishes_cb { est_cb_rect } else { containing_cb };
    let child_vp = if establishes_fixed_cb(st) { est_cb_rect } else { vp };

    let mut children = Vec::new();
    let mut deferred_abs: Vec<(NodeId, Option<&'h str>, Option<NodeId>)> = Vec::new();
    let mut deferred_pseudo_abs: Vec<(NodeId, &'a ComputedStyle, &'a str, Option<&'h str>, Option<NodeId>)> = Vec::new();
    let mut floats: Vec<FloatRect> = inherited_floats;
    let mut cur_y = inner_y;

    let before_pseudo = ctx
        .pseudos
        .and_then(|p| p.before.get(&id))
        .and_then(|pst| pseudo_visible_content(pst).map(|s| (pst.as_ref(), s)))
        .and_then(|(pst, s)| {
            if matches!(pst.position, Position::Absolute | Position::Fixed) {
                deferred_pseudo_abs.push((id, pst, s, cur_href, cur_link));
                None
            } else {
                Some((pst, s))
            }
        });
    let after_pseudo = ctx
        .pseudos
        .and_then(|p| p.after.get(&id))
        .and_then(|pst| pseudo_visible_content(pst).map(|s| (pst.as_ref(), s)))
        .and_then(|(pst, s)| {
            if matches!(pst.position, Position::Absolute | Position::Fixed) {
                deferred_pseudo_abs.push((id, pst, s, cur_href, cur_link));
                None
            } else {
                Some((pst, s))
            }
        });

    if st.display.is_flex() {
        let mut fg_abs = Vec::new();
        let h = layout_flex(
            doc, styles, id, st, inner_x, inner_y, inner_w, my_avail_h, child_cb, child_vp,
            cur_href, cur_link, ctx, before_pseudo, after_pseudo, &mut children, &mut fg_abs,
            depth + 1,
        );
        deferred_abs.extend(fg_abs.into_iter().map(|cid| (cid, cur_href, cur_link)));
        cur_y += h;
    } else if st.display.is_grid() {
        let mut fg_abs = Vec::new();
        let h = layout_grid(
            doc, styles, id, st, inner_x, inner_y, inner_w, my_avail_h, child_cb, child_vp,
            cur_href, cur_link, ctx, before_pseudo, after_pseudo, &mut children, &mut fg_abs,
            depth + 1,
        );
        deferred_abs.extend(fg_abs.into_iter().map(|cid| (cid, cur_href, cur_link)));
        cur_y += h;
    } else if st.display == Display::Table {
        let (tw, h) = layout_table(
            doc, styles, id, st, inner_x, inner_y, inner_w, child_cb, child_vp,
            cur_href, cur_link, ctx, &mut children, depth + 1,
        );
        if st.width == SizeVal::Auto && st.width_calc().is_none() {
            let shrunk_w = clamp_box_width(tw + pad_x, avail_w, st);
            if shrunk_w < box_w - 0.01 {
                box_w = shrunk_w;
                let new_bx = if st.margin_auto_left && st.margin_auto_right && box_w < avail_w {
                    x + (avail_w - box_w) * 0.5
                } else if st.margin_auto_left && box_w < avail_w {
                    x + (avail_w - box_w) - st.margin.right
                } else {
                    x + st.margin.left
                };
                let dx = new_bx - bx;
                if dx.abs() > 0.001 {
                    for ch in &mut children {
                        shift_box(ch, dx, 0.0);
                    }
                    bx = new_bx;
                }
            }
        }
        cur_y += h;
    } else {
        let max_lines = if st.line_clamp > 0
            && (st.line_clamp_standard
                || (st.webkit_box && st.webkit_box_vertical && st.clips_overflow()))
        {
            Some(st.line_clamp as usize)
        } else {
            None
        };
        let flow = BlockFlowCtx {
            inner_x,
            inner_w,
            my_avail_h,
            text_align: st.text_align,
            max_lines,
            child_cb,
            child_vp,
            ctx,
        };
        let mut state = BlockFlowState {
            cur_y,
            prev_mb: 0.0,
            lines_emitted: 0,
            inline_run: Vec::new(),
            floats,
            children,
            deferred_abs,
            deferred_pseudo_abs,
        };

        if let Some((pst, ptext)) = before_pseudo {
            push_pseudo_in_block(
                id, pst, ptext, inner_x, &mut state.cur_y, Some(&mut state.prev_mb), inner_w, my_avail_h,
                cur_href, cur_link, ctx.metrics, &mut state.inline_run, &mut state.children,
            );
        }

        layout_block_flow_children(doc, styles, id, st, cur_href, cur_link, &flow, &mut state, depth, 0);

        if let Some((pst, ptext)) = after_pseudo {
            if pseudo_is_box(pst, ptext) && !pst.display.is_inline_level() {
                flush_block_inlines(&flow, &mut state);
            }
            push_pseudo_in_block(
                id, pst, ptext, inner_x, &mut state.cur_y, None, inner_w, my_avail_h,
                cur_href, cur_link, ctx.metrics, &mut state.inline_run, &mut state.children,
            );
        }
        flush_block_inlines(&flow, &mut state);

        cur_y = state.cur_y;
        floats = state.floats;
        children = state.children;
        deferred_abs = state.deferred_abs;
        deferred_pseudo_abs = state.deferred_pseudo_abs;
    }

    if !floats.is_empty() && (creates_bfc(st) || doc.body() == Some(id)) {
        for f in &floats {
            cur_y = cur_y.max(f.y + f.h);
        }
    } else if !creates_bfc(st) && floats.len() > inherited_float_count {
        ctx.active_floats.borrow_mut().extend_from_slice(&floats[inherited_float_count..]);
    }

    let natural_h = (cur_y - inner_y).max(0.0);
    let mut content_h = natural_h;
    if let Some(eh) = explicit_avail_h {
        content_h = eh;
    } else if let Some(ah) = ar_content_h {
        content_h = content_h.max(ah);
    }
    if let Some(min_h) = resolve_opt_len_calc(st.min_height, st.min_height_calc(), avail_h) {
        let mh = if st.box_sizing_border {
            (min_h - st.padding.top - st.padding.bottom - st.border_width.top - st.border_width.bottom).max(0.0)
        } else {
            min_h
        };
        content_h = content_h.max(mh);
    }
    if let Some(max_h) = resolve_opt_len_calc(st.max_height, st.max_height_calc(), avail_h) {
        let mh = if st.box_sizing_border {
            (max_h - st.padding.top - st.padding.bottom - st.border_width.top - st.border_width.bottom).max(0.0)
        } else {
            max_h
        };
        content_h = content_h.min(mh);
    }

    if elem_tag == "button"
        && matches!(st.display, Display::InlineBlock | Display::Inline | Display::Block)
    {
        let v_dy = if content_h > natural_h + 0.5 {
            (content_h - natural_h) * 0.5
        } else {
            0.0
        };
        let center_h = st.text_align == TextAlign::Center;
        if v_dy > 0.0 || center_h {
            for ch in &mut children {
                if matches!(ch.style.position, Position::Absolute | Position::Fixed) {
                    continue;
                }
                let mut h_dx = 0.0f32;
                if center_h
                    && ch.style.position == Position::Static
                    && !matches!(ch.kind, BoxKind::TextRun { .. })
                    && is_block_level_display(ch.style.display)
                    && ch.rect.w < inner_w - 0.5
                    && ch.style.margin_auto_left == ch.style.margin_auto_right
                    && (ch.style.margin_auto_left
                        || (ch.style.margin.left - ch.style.margin.right).abs() < 0.01)
                {
                    let target_x = inner_x + (inner_w - ch.rect.w) * 0.5;
                    h_dx = target_x - ch.rect.x;
                }
                if h_dx.abs() > 0.001 || v_dy > 0.0 {
                    shift_box(ch, h_dx, v_dy);
                }
            }
        }
    }

    let total_h = content_h + st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    let final_rect = RectF { x: bx, y: by, w: box_w, h: total_h };
    let resolved_cb = if establishes_cb { final_rect } else { containing_cb };

    let resolved_vp = if establishes_fixed_cb(st) { resolved_cb } else { vp };
    if !deferred_pseudo_abs.is_empty() {
        layout_deferred_pseudo_abs(deferred_pseudo_abs, resolved_cb, resolved_vp, ctx.metrics, &mut children);
    }
    for (cid, ahref, alink) in deferred_abs {
        let cst = resolve_child_style(doc, styles, cid, st, ctx);
        let oop = layout_out_of_flow(doc, styles, cid, cst.as_ref(), resolved_cb, resolved_vp, ahref, alink, ctx, depth + 1);
        children.push(oop);
    }

    let (scroll_content_w, scroll_content_h, scroll_x, scroll_y) = if is_scrollable_style(st) {
        let mut max_r = 0.0f32;
        let mut max_b = 0.0f32;
        for ch in &children {
            subtree_max_extent(ch, final_rect.x, final_rect.y, &mut max_r, &mut max_b);
        }
        let sc_w = if children.is_empty() {
            final_rect.w
        } else {
            (max_r + st.padding.right).max(final_rect.w)
        };
        let sc_h = if children.is_empty() {
            final_rect.h
        } else {
            (max_b + st.padding.bottom).max(final_rect.h)
        };
        let max_sx = if is_scrollable_axis(st.overflow_x) {
            (sc_w - final_rect.w).max(0.0)
        } else {
            0.0
        };
        let max_sy = if is_scrollable_axis(st.overflow_y) {
            (sc_h - final_rect.h).max(0.0)
        } else {
            0.0
        };
        let (req_sx, req_sy) = ctx.box_scrolls.get(&id).copied().unwrap_or((0.0, 0.0));
        (sc_w, sc_h, req_sx.clamp(0.0, max_sx), req_sy.clamp(0.0, max_sy))
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };

    let sticky_rect = if is_scrollable_style(st) {
        RectF {
            x: final_rect.x,
            y: final_rect.y,
            w: scroll_content_w.max(final_rect.w),
            h: scroll_content_h.max(final_rect.h),
        }
    } else {
        final_rect
    };
    for ch in &mut children {
        if ch.style.position == Position::Sticky {
            ch.sticky_bounds = Some(sticky_rect);
        }
    }

    let result = build_boxed_container(
        id,
        st,
        final_rect,
        containing_cb,
        avail_w,
        avail_h,
        scroll_content_w,
        scroll_content_h,
        scroll_x,
        scroll_y,
        children,
    );
    if let Some(key) = cache_key {
        store_layout_cache(doc, id, key, x, y, containing_cb, vp, &result, ctx);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn layout_out_of_flow(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    parent_cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    depth: usize,
) -> LayoutBox {
    let cb = if st.position == Position::Fixed { vp } else { parent_cb };
    let st_pad = with_resolved_padding(st, cb.w);
    let st = st_pad.as_ref();
    let left_o = resolve_opt_len_calc(st.left, st.left_calc(), Some(cb.w));
    let right_o = resolve_opt_len_calc(st.right, st.right_calc(), Some(cb.w));
    let top_o = resolve_opt_len_calc(st.top, st.top_calc(), Some(cb.h));
    let bottom_o = resolve_opt_len_calc(st.bottom, st.bottom_calc(), Some(cb.h));

    let avail_w = match (st.width_calc().is_none(), st.width, left_o, right_o) {
        (true, SizeVal::Auto, Some(l), Some(r)) => (cb.w - l - r).max(0.0),
        _ => cb.w,
    };
    let mut tmp_style = st.clone();
    if st.height_calc().is_none() && matches!(st.height, SizeVal::Auto) {
        if let (Some(t), Some(b)) = (top_o, bottom_o) {
            tmp_style.height = SizeVal::Px((cb.h - t - b).max(0.0));
        }
    }

    let mut b = *layout_block(
        doc, styles, id, &tmp_style, 0.0, 0.0, avail_w, Some(cb.h), cb, vp, link_href, link_node, ctx, depth,
    );
    b.style = Rc::new(st.clone());
    let target_x = if let Some(l) = left_o {
        cb.x + l + st.margin.left
    } else if let Some(r) = right_o {
        cb.x + cb.w - r - b.rect.w - st.margin.right
    } else {
        cb.x + st.margin.left
    };
    let target_y = if let Some(t) = top_o {
        cb.y + t + st.margin.top
    } else if let Some(bt) = bottom_o {
        cb.y + cb.h - bt - b.rect.h - st.margin.bottom
    } else {
        cb.y + st.margin.top
    };
    let dx = target_x - b.rect.x;
    let dy = target_y - b.rect.y;
    shift_box(&mut b, dx, dy);
    b
}

enum FlexItem<'s> {
    Elem(NodeId, ResolvedStyle<'s>),
    Text(NodeId, String),
    Pseudo(NodeId, Box<ComputedStyle>, String),
}

fn intrinsic_width(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    ctx: &BuildCtx<'_>,
    avail_w: f32,
) -> f32 {
    intrinsic_width_inner(doc, styles, id, None, ctx, avail_w, 0).0
}

#[inline(never)]
fn lookup_intrinsic_cache(
    doc: &Document,
    id: NodeId,
    avail_w: f32,
    pad_b: f32,
    avail_w_q: u32,
    ctx: &BuildCtx<'_>,
) -> Option<(f32, bool, bool)> {
    {
        let cache = ctx.intrinsic_w_cache.borrow();
        if let Some(&raw) = cache.get(&(id, INTRINSIC_UNCLAMPED_KEY)) {
            let cap = avail_w.max(pad_b);
            return Some((raw.min(cap), raw > cap, false));
        }
        if let Some(&cached) = cache.get(&(id, avail_w_q)) {
            return Some((cached, true, false));
        }
    }
    if let Some(ref lc_cell) = ctx.layout_cache {
        if is_node_layout_clean(doc, id, ctx.has_shadow_roots) {
            let node_gen = doc.node_generation(id);
            let hit = {
                let lc = lc_cell.borrow();
                if let Some(&raw) = lc.intrinsic_widths.get(&(id, node_gen, INTRINSIC_UNCLAMPED_KEY)) {
                    Some((raw, true))
                } else {
                    lc.intrinsic_widths
                        .get(&(id, node_gen, avail_w_q))
                        .map(|&v| (v, false))
                }
            };
            if let Some((val, is_unclamped)) = hit {
                if is_unclamped {
                    ctx.intrinsic_w_cache
                        .borrow_mut()
                        .insert((id, INTRINSIC_UNCLAMPED_KEY), val);
                    let cap = avail_w.max(pad_b);
                    return Some((val.min(cap), val > cap, false));
                } else {
                    ctx.intrinsic_w_cache
                        .borrow_mut()
                        .insert((id, avail_w_q), val);
                    return Some((val, true, false));
                }
            }
        }
    }
    None
}

#[inline(never)]
fn store_intrinsic_cache(
    doc: &Document,
    id: NodeId,
    store_key: u32,
    store_val: f32,
    ctx: &BuildCtx<'_>,
) {
    ctx.intrinsic_w_cache.borrow_mut().insert((id, store_key), store_val);
    if let Some(ref lc_cell) = ctx.layout_cache {
        let node_gen = doc.node_generation(id);
        let mut lc = lc_cell.borrow_mut();
        let pkey = (id, node_gen, store_key);
        if lc.intrinsic_widths.len() < MAX_LAYOUT_CACHE_ENTRIES
            || lc.intrinsic_widths.contains_key(&pkey)
        {
            lc.intrinsic_widths.insert(pkey, store_val);
        }
    }
}

#[inline(never)]
fn intrinsic_leaf_width(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    avail_w: f32,
    pad_b: f32,
    ctx: &BuildCtx<'_>,
) -> Option<f32> {
    let e = doc.elem(id)?;
    let replaced_style = || -> std::borrow::Cow<'_, ComputedStyle> {
        let has_pct_w = matches!(st.width, SizeVal::Pct(_))
            || st.width_calc().is_some_and(CalcExpr::has_pct);
        if has_pct_w {
            let mut adj = st.clone();
            adj.width = SizeVal::Auto;
            if let Some(r) = adj.rare.as_deref_mut() { r.width_calc = None; }
            std::borrow::Cow::Owned(adj)
        } else {
            std::borrow::Cow::Borrowed(st)
        }
    };
    match e.tag.as_str() {
        "img" => {
            let rst = replaced_style();
            let (src, density) = doc
                .effective_img_src_with_density(id, 1.0)
                .unwrap_or_else(|| (String::new(), 1.0));
            Some((compute_img_size(rst.as_ref(), &src, density, avail_w, None, ctx.img_sizes).0 + pad_b).min(avail_w.max(0.0)))
        }
        "svg" => {
            let rst = replaced_style();
            let (nw, nh) = svg_intrinsic_size(doc, id, rst.as_ref(), None, None);
            Some((compute_replaced_size(rst.as_ref(), nw, nh, avail_w, None).0 + pad_b).min(avail_w.max(0.0)))
        }
        "video" => {
            let rst = replaced_style();
            let nw = e.get_attr("width").and_then(parse_attr_len).unwrap_or(320.0);
            let nh = e.get_attr("height").and_then(parse_attr_len).unwrap_or(180.0);
            Some((compute_replaced_size(rst.as_ref(), nw, nh, avail_w, None).0 + pad_b).min(avail_w.max(0.0)))
        }
        "audio" => {
            let rst = replaced_style();
            Some((compute_replaced_size(rst.as_ref(), 300.0, 40.0, avail_w, None).0 + pad_b).min(avail_w.max(0.0)))
        }
        "canvas" => {
            let rst = replaced_style();
            let (nw, nh) = canvas_intrinsic_size(doc, id);
            Some((compute_replaced_size(rst.as_ref(), nw, nh, avail_w, None).0 + pad_b).min(avail_w.max(0.0)))
        }
        "iframe" => {
            let rst = replaced_style();
            let nw = e.get_attr("width").and_then(parse_attr_len).unwrap_or(300.0);
            let nh = e.get_attr("height").and_then(parse_attr_len).unwrap_or(150.0);
            Some((compute_replaced_size(rst.as_ref(), nw, nh, avail_w, None).0 + pad_b).min(avail_w.max(0.0)))
        }
        "input" => {
            let kind = e.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            let w = if kind == "checkbox" || kind == "radio" {
                18.0
            } else if matches!(kind.as_str(), "submit" | "button" | "reset") {
                let label = if e.value.is_empty() { "Submit" } else { e.value.as_str() };
                let (tw, _) = ctx.metrics.measure(label, st.font_size, st.font_weight, false, false, &st.font_family);
                (tw + 24.0).max(56.0)
            } else if kind == "image" {
                if let Some(src) = e.get_attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                    (compute_img_size(st, src, 1.0, avail_w, None, ctx.img_sizes).0 + pad_b).min(avail_w.max(0.0))
                } else {
                    let label = e.get_attr("alt").map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Submit");
                    let (tw, _) = ctx.metrics.measure(label, st.font_size, st.font_weight, false, false, &st.font_family);
                    (tw + 24.0).max(56.0)
                }
            } else if kind == "file" {
                240.0
            } else if kind == "color" {
                44.0
            } else if kind == "range" {
                150.0
            } else {
                210.0
            };
            Some(w)
        }
        "button" if !button_is_container(doc, styles, id, st) => {
            let label = doc.text_content(id);
            let (tw, _) = ctx.metrics.measure(label.trim(), st.font_size, st.font_weight, false, false, &st.font_family);
            let base_w = if let Some(ew) = resolve_opt_len_calc(st.width, st.width_calc(), Some(avail_w)) {
                if st.box_sizing_border { ew.max(pad_b) } else { ew + pad_b }
            } else {
                (tw + pad_b).max(52.0)
            };
            Some(clamp_box_width(base_w, avail_w, st))
        }
        _ => None,
    }
}

fn intrinsic_width_inner(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st_override: Option<&ComputedStyle>,
    ctx: &BuildCtx<'_>,
    avail_w: f32,
    depth: usize,
) -> (f32, bool, bool) {
    if depth > MAX_LAYOUT_DEPTH {
        return (0.0, true, true);
    }
    let raw_st = st_override.unwrap_or(&styles[id.0]);
    let has_pct_pad = !raw_st.padding_pct.is_zero();
    let st_pad = with_resolved_padding(raw_st, avail_w);
    let st = st_pad.as_ref();
    let pad_b = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let avail_w_q = (avail_w.max(0.0) as u32).min(INTRINSIC_UNCLAMPED_KEY - 1);
    let use_persistent = !ctx.has_active_container_rules() && st_override.is_none();
    if use_persistent {
        if let Some(hit) = lookup_intrinsic_cache(doc, id, avail_w, pad_b, avail_w_q, ctx) {
            return hit;
        }
    }
    if let Some(w) = intrinsic_leaf_width(doc, styles, id, st, avail_w, pad_b, ctx) {
        if use_persistent {
            store_intrinsic_cache(doc, id, avail_w_q, w, ctx);
        }
        return (w, true, false);
    }
    let ch_ids = layout_children(doc, styles, id);
    let mut avail_dep = has_pct_pad;
    let mut depth_hit = false;
    let content_w = if st.display.is_flex() {
        let is_col = st.flex_dir == FlexDirection::Column;
        let mut acc = 0.0f32;
        let mut cnt = 0usize;
        let push_item = |acc: &mut f32, cnt: &mut usize, w: f32| {
            if is_col {
                *acc = acc.max(w);
            } else {
                *acc += w;
            }
            *cnt += 1;
        };
        let add_pseudo = |pst: &ComputedStyle,
                          ptext: &str,
                          acc: &mut f32,
                          cnt: &mut usize,
                          avail_dep: &mut bool| {
            if matches!(pst.position, Position::Absolute | Position::Fixed) {
                return;
            }
            let mx = (if pst.margin_auto_left { 0.0 } else { pst.margin.left.max(0.0) })
                + (if pst.margin_auto_right { 0.0 } else { pst.margin.right.max(0.0) });
            let pw = pseudo_flex_width(pst, ptext, avail_w, ctx.metrics, Some(avail_dep), false);
            push_item(acc, cnt, pw + mx);
        };
        if let Some((pst, ptext)) = ctx
            .pseudos
            .and_then(|p| p.before.get(&id))
            .and_then(|ps| pseudo_visible_content(ps).map(|s| (ps.as_ref(), s)))
        {
            add_pseudo(pst, ptext, &mut acc, &mut cnt, &mut avail_dep);
        }
        for &c in &ch_ids {
            match &doc.nodes[c.0].kind {
                NodeKind::Element(_) => {
                    let cst_cow = resolve_child_style(doc, styles, c, st, ctx);
                    let cst = cst_cow.as_ref();
                    if cst.display == Display::None
                        || matches!(cst.position, Position::Absolute | Position::Fixed)
                    {
                        continue;
                    }
                    let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left.max(0.0) })
                        + (if cst.margin_auto_right { 0.0 } else { cst.margin.right.max(0.0) });
                    let cpad = resolve_padding_edges(cst, avail_w);
                    let cpb = cpad.left + cpad.right + cst.border_width.left + cst.border_width.right;
                    if !cst.padding_pct.is_zero() {
                        avail_dep = true;
                    }
                    let cw = if let Some(expr) = cst.width_calc() {
                        if expr.has_pct() {
                            avail_dep = true;
                        }
                        let px = expr.eval(avail_w);
                        if cst.box_sizing_border || expr.has_pct() { px } else { px + cpb }
                    } else {
                        match cst.width {
                            SizeVal::Px(px) => {
                                if cst.box_sizing_border { px.max(cpb) } else { px + cpb }
                            }
                            _ => {
                                let child_ovr = cst_cow.owned_override();
                                let (w, dep, dh) = intrinsic_width_inner(doc, styles, c, child_ovr, ctx, avail_w, depth + 1);
                                avail_dep |= dep;
                                depth_hit |= dh;
                                w
                            }
                        }
                    };
                    push_item(&mut acc, &mut cnt, cw + mx);
                }
                NodeKind::Text(t) => {
                    let tst = text_node_raw_style(doc, styles, c, st);
                    let s = normalize_ws(t, tst.white_space);
                    if !s.trim().is_empty() {
                        let tw = if tst.white_space.preserves_newlines() {
                            let src = if tst.white_space.preserves_spaces() {
                                s.as_str()
                            } else {
                                s.trim_matches(' ')
                            };
                            measure_max_line_width(src, tst, ctx.metrics)
                        } else {
                            ctx.metrics
                                .measure(
                                    s.trim(),
                                    tst.font_size,
                                    tst.font_weight,
                                    tst.font_italic,
                                    tst.font_mono,
                                    &tst.font_family,
                                )
                                .0
                        };
                        push_item(&mut acc, &mut cnt, tw);
                    }
                }
                _ => {}
            }
        }
        if let Some((pst, ptext)) = ctx
            .pseudos
            .and_then(|p| p.after.get(&id))
            .and_then(|ps| pseudo_visible_content(ps).map(|s| (ps.as_ref(), s)))
        {
            add_pseudo(pst, ptext, &mut acc, &mut cnt, &mut avail_dep);
        }
        if is_col {
            acc
        } else {
            acc + st.col_gap * cnt.saturating_sub(1) as f32
        }
    } else if st.display.is_grid() && !st.grid_template_cols().is_empty() {
        let num_cols = st.grid_template_cols().len();
        let mut col_ws = vec![0.0f32; num_cols];
        for (ci, track) in st.grid_template_cols().iter().enumerate() {
            match track {
                GridTrack::Px(px) => col_ws[ci] = px.max(0.0),
                GridTrack::Pct(p) => {
                    avail_dep = true;
                    col_ws[ci] = (avail_w * p / 100.0).max(0.0);
                }
                GridTrack::MinMax(min_t, max_t) => match (min_t.as_ref(), max_t.as_ref()) {
                    (_, GridTrack::Px(px)) => col_ws[ci] = px.max(0.0),
                    (GridTrack::Px(px), _) => col_ws[ci] = px.max(0.0),
                    _ => {}
                },
                GridTrack::AutoFill(inner) | GridTrack::AutoFit(inner) => match inner.as_ref() {
                    GridTrack::Px(px) => col_ws[ci] = px.max(0.0),
                    GridTrack::MinMax(min_t, _) => {
                        if let GridTrack::Px(px) = min_t.as_ref() {
                            col_ws[ci] = px.max(0.0);
                        }
                    }
                    _ => {}
                },
                GridTrack::Fr(_) | GridTrack::Auto | GridTrack::MinContent | GridTrack::MaxContent => {}
            }
        }
        let mut auto_col = 0usize;
        for &c in &ch_ids {
            if !matches!(doc.nodes[c.0].kind, NodeKind::Element(_)) {
                continue;
            }
            let cst_cow = resolve_child_style(doc, styles, c, st, ctx);
            let cst = cst_cow.as_ref();
            if cst.display == Display::None
                || matches!(cst.position, Position::Absolute | Position::Fixed)
            {
                continue;
            }
            let col_idx = match cst.grid_col().unwrap_or(&DEFAULT_GRID_PLACEMENT).start {
                GridLine::Line(n) if n >= 1 => ((n - 1) as usize).min(num_cols - 1),
                _ => {
                    let i = auto_col % num_cols;
                    auto_col += 1;
                    i
                }
            };
            if matches!(st.grid_template_cols()[col_idx], GridTrack::Px(_) | GridTrack::Pct(_)) {
                continue;
            }
            let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left.max(0.0) })
                + (if cst.margin_auto_right { 0.0 } else { cst.margin.right.max(0.0) });
            let cw = if matches!(st.grid_template_cols()[col_idx], GridTrack::MinContent) {
                min_content_width(doc, styles, c, cst_cow.owned_override(), ctx, avail_w, depth + 1)
            } else {
                let (w, dep, dh) = intrinsic_width_inner(doc, styles, c, cst_cow.owned_override(), ctx, avail_w, depth + 1);
                avail_dep |= dep;
                depth_hit |= dh;
                w
            };
            col_ws[col_idx] = col_ws[col_idx].max(cw + mx);
        }
        let track_sum: f32 = col_ws.iter().sum();
        track_sum + st.col_gap * num_cols.saturating_sub(1) as f32
    } else {
        let has_block_child = ch_ids.iter().any(|&c| {
            if !matches!(doc.nodes[c.0].kind, NodeKind::Element(_)) {
                return false;
            }
            let cst = resolve_child_style(doc, styles, c, st, ctx);
            cst.display != Display::None
                && !matches!(cst.position, Position::Absolute | Position::Fixed)
                && !cst.display.is_inline_level()
        });
        if has_block_child {
            let mut max_w = 0.0f32;
            for &c in &ch_ids {
                if !matches!(doc.nodes[c.0].kind, NodeKind::Element(_)) {
                    continue;
                }
                let cst_cow = resolve_child_style(doc, styles, c, st, ctx);
                let cst = cst_cow.as_ref();
                if cst.display == Display::None
                    || matches!(cst.position, Position::Absolute | Position::Fixed)
                {
                    continue;
                }
                let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left.max(0.0) })
                    + (if cst.margin_auto_right { 0.0 } else { cst.margin.right.max(0.0) });
                let cpad = resolve_padding_edges(cst, avail_w);
                let cpb = cpad.left + cpad.right + cst.border_width.left + cst.border_width.right;
                if !cst.padding_pct.is_zero() {
                    avail_dep = true;
                }
                let w = if let Some(expr) = cst.width_calc() {
                    if expr.has_pct() {
                        avail_dep = true;
                    }
                    let px = expr.eval(avail_w);
                    if cst.box_sizing_border || expr.has_pct() {
                        px
                    } else {
                        px + cpb
                    }
                } else {
                    match cst.width {
                        SizeVal::Px(px) => {
                            if cst.box_sizing_border { px.max(cpb) } else { px + cpb }
                        }
                        _ => {
                            let child_ovr = cst_cow.owned_override();
                            let (cw, dep, dh) = intrinsic_width_inner(doc, styles, c, child_ovr, ctx, avail_w, depth + 1);
                            avail_dep |= dep;
                            depth_hit |= dh;
                            cw
                        }
                    }
                };
                let total_w = w + mx;
                if total_w > max_w {
                    max_w = total_w;
                }
            }
            max_w
        } else {
            let has_inline_elem = ch_ids
                .iter()
                .any(|&c| matches!(doc.nodes[c.0].kind, NodeKind::Element(_)));
            if has_inline_elem {
                let mut max_line = 0.0f32;
                let mut sum = 0.0f32;
                let mut has_content = false;
                let mut pending_space: Option<f32> = None;
                for &c in &ch_ids {
                    match &doc.nodes[c.0].kind {
                        NodeKind::Text(t) => {
                            let tst = text_node_raw_style(doc, styles, c, st);
                            if tst.white_space.preserves_spaces() {
                                if !t.is_empty() {
                                    let norm = normalize_ws(t, tst.white_space);
                                    for (li, seg) in norm.split('\n').enumerate() {
                                        if li > 0 {
                                            max_line = max_line.max(sum);
                                            sum = 0.0;
                                            has_content = false;
                                            pending_space = None;
                                        }
                                        if !seg.is_empty() {
                                            if let Some(sp) = pending_space.take() {
                                                if has_content {
                                                    sum += sp;
                                                }
                                            }
                                            let (tw, _) = ctx.metrics.measure(seg, tst.font_size, tst.font_weight, tst.font_italic, tst.font_mono, &tst.font_family);
                                            sum += tw;
                                            has_content = true;
                                        }
                                    }
                                }
                                continue;
                            }
                            let norm = normalize_ws(t, tst.white_space);
                            let multi = tst.white_space.preserves_newlines() && norm.contains('\n');
                            for (li, seg) in norm.split('\n').enumerate() {
                                if multi && li > 0 {
                                    max_line = max_line.max(sum);
                                    sum = 0.0;
                                    has_content = false;
                                    pending_space = None;
                                }
                                let has_lead = seg.starts_with(' ');
                                let has_trail = seg.ends_with(' ');
                                let core = seg.trim();
                                if core.is_empty() {
                                    if has_content && pending_space.is_none() && (has_lead || has_trail) {
                                        let (sp_w, _) = ctx.metrics.measure(" ", tst.font_size, tst.font_weight, tst.font_italic, tst.font_mono, &tst.font_family);
                                        pending_space = Some(sp_w);
                                    }
                                } else {
                                    if has_content && (pending_space.is_some() || has_lead) {
                                        let sp_w = pending_space.take().unwrap_or_else(|| {
                                            ctx.metrics.measure(" ", tst.font_size, tst.font_weight, tst.font_italic, tst.font_mono, &tst.font_family).0
                                        });
                                        sum += sp_w;
                                    } else {
                                        pending_space = None;
                                    }
                                    let (tw, _) = ctx.metrics.measure(core, tst.font_size, tst.font_weight, tst.font_italic, tst.font_mono, &tst.font_family);
                                    sum += tw;
                                    has_content = true;
                                    if has_trail {
                                        let (sp_w, _) = ctx.metrics.measure(" ", tst.font_size, tst.font_weight, tst.font_italic, tst.font_mono, &tst.font_family);
                                        pending_space = Some(sp_w);
                                    }
                                }
                            }
                        }
                        NodeKind::Element(ce) => {
                            let cst_cow = resolve_child_style(doc, styles, c, st, ctx);
                            let cst = cst_cow.as_ref();
                            if cst.display == Display::None || matches!(cst.position, Position::Absolute | Position::Fixed) {
                                continue;
                            }
                            let is_leaf_inline = matches!(
                                ce.tag.as_str(),
                                "img" | "svg" | "video" | "audio" | "canvas" | "iframe" | "input" | "select" | "textarea" | "button"
                            ) || matches!(cst.display, Display::InlineBlock | Display::InlineFlex | Display::InlineGrid);
                            let lead_child_ws = !is_leaf_inline
                                && cst.display == Display::Inline
                                && doc.nodes[c.0].children.first().is_some_and(|&fc| {
                                    matches!(&doc.nodes[fc.0].kind, NodeKind::Text(t) if t.starts_with(char::is_whitespace))
                                });
                            let trail_child_ws = !is_leaf_inline
                                && cst.display == Display::Inline
                                && doc.nodes[c.0].children.last().is_some_and(|&lc| {
                                    matches!(&doc.nodes[lc.0].kind, NodeKind::Text(t) if t.ends_with(char::is_whitespace))
                                });
                            if has_content && (pending_space.is_some() || lead_child_ws) {
                                let sp_w = pending_space.take().unwrap_or_else(|| {
                                    ctx.metrics.measure(" ", cst.font_size, cst.font_weight, cst.font_italic, cst.font_mono, &cst.font_family).0
                                });
                                sum += sp_w;
                            } else {
                                pending_space = None;
                            }
                            let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left.max(0.0) })
                                + (if cst.margin_auto_right { 0.0 } else { cst.margin.right.max(0.0) });
                            let child_ovr = cst_cow.owned_override();
                            let (cw, dep, dh) = intrinsic_width_inner(doc, styles, c, child_ovr, ctx, avail_w, depth + 1);
                            avail_dep |= dep;
                            depth_hit |= dh;
                            sum += cw + mx + if is_leaf_inline { 4.0 } else { 0.0 };
                            has_content = true;
                            if trail_child_ws {
                                let (sp_w, _) = ctx.metrics.measure(" ", cst.font_size, cst.font_weight, cst.font_italic, cst.font_mono, &cst.font_family);
                                pending_space = Some(sp_w);
                            }
                        }
                        _ => {}
                    }
                }
                max_line.max(sum)
            } else {
                let txt = doc.text_content(id);
                let norm = normalize_ws(&txt, st.white_space);
                if st.white_space.preserves_newlines() {
                    let src = if st.white_space.preserves_spaces() {
                        norm.as_str()
                    } else {
                        norm.trim_matches(' ')
                    };
                    measure_max_line_width(src, st, ctx.metrics)
                } else {
                    ctx.metrics
                        .measure(
                            norm.trim(),
                            st.font_size,
                            st.font_weight,
                            st.font_italic,
                            st.font_mono,
                            &st.font_family,
                        )
                        .0
                }
            }
        }
    };
    let raw = content_w + pad_b;
    let cap = avail_w.max(pad_b);
    let result = raw.min(cap);
    if !depth_hit && use_persistent {
        let (store_key, store_val) = if !avail_dep {
            (INTRINSIC_UNCLAMPED_KEY, raw)
        } else {
            (avail_w_q, result)
        };
        store_intrinsic_cache(doc, id, store_key, store_val, ctx);
    }
    (result, avail_dep || raw > cap, depth_hit)
}

fn min_text_word_width(t: &str, tst: &ComputedStyle, metrics: &dyn TextMetrics) -> f32 {
    if tst.white_space == WhiteSpace::Pre {
        let norm = normalize_ws(t, WhiteSpace::Pre);
        return measure_max_line_width(&norm, tst, metrics);
    }
    let normalized = normalize_ws(t, tst.white_space);
    if tst.white_space == WhiteSpace::NoWrap {
        let trimmed = normalized.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        return metrics
            .measure(
                trimmed,
                tst.font_size,
                tst.font_weight,
                tst.font_italic,
                tst.font_mono,
                &tst.font_family,
            )
            .0;
    }
    let mut max_w = 0.0f32;
    for seg in normalized.split('\n') {
        for tok in split_words(seg) {
            if tok == " " || tok == "\t" {
                continue;
            }
            let (tw, _) = metrics.measure(
                tok,
                tst.font_size,
                tst.font_weight,
                tst.font_italic,
                tst.font_mono,
                &tst.font_family,
            );
            max_w = max_w.max(tw);
        }
    }
    max_w
}

fn pseudo_flex_width(
    pst: &ComputedStyle,
    s: &str,
    iw: f32,
    metrics: &dyn TextMetrics,
    avail_dep: Option<&mut bool>,
    clamp_auto: bool,
) -> f32 {
    let mut dep = !pst.padding_pct.is_zero();
    let pst_pad = with_resolved_padding(pst, iw);
    let pst = pst_pad.as_ref();
    let pad_b = pst.padding.left + pst.padding.right + pst.border_width.left + pst.border_width.right;
    let mut w = if pst.flex_basis_calc().is_some() || !matches!(pst.flex_basis, SizeVal::Auto) {
        let is_pct = matches!(pst.flex_basis, SizeVal::Pct(_))
            || pst.flex_basis_calc().is_some_and(CalcExpr::has_pct);
        dep |= is_pct;
        let raw = resolve_len_calc(pst.flex_basis, pst.flex_basis_calc(), iw).unwrap_or(0.0);
        if pst.box_sizing_border || is_pct {
            raw.max(pad_b)
        } else {
            raw + pad_b
        }
    } else if let Some(expr) = pst.width_calc() {
        let is_pct = expr.has_pct();
        dep |= is_pct;
        let px = expr.eval(iw);
        if pst.box_sizing_border || is_pct {
            px.max(pad_b)
        } else {
            px + pad_b
        }
    } else {
        match pst.width {
            SizeVal::Px(px) => {
                if pst.box_sizing_border {
                    px.max(pad_b)
                } else {
                    px + pad_b
                }
            }
            SizeVal::Pct(p) => {
                dep = true;
                (iw * p / 100.0).max(pad_b)
            }
            SizeVal::Auto => {
                let (tw, _) = metrics.measure(
                    s,
                    pst.font_size,
                    pst.font_weight,
                    pst.font_italic,
                    pst.font_mono,
                    &pst.font_family,
                );
                if clamp_auto {
                    (tw + pad_b).min(iw)
                } else {
                    tw + pad_b
                }
            }
        }
    };
    if matches!(pst.min_width, SizeVal::Pct(_))
        || matches!(pst.max_width, SizeVal::Pct(_))
        || pst.min_width_calc().is_some_and(CalcExpr::has_pct)
        || pst.max_width_calc().is_some_and(CalcExpr::has_pct)
    {
        dep = true;
    }
    if let Some(d) = avail_dep {
        *d |= dep;
    }
    let (min_w, max_w) = flex_item_width_bounds(pst, iw);
    w = w.min(max_w).max(min_w);
    w.max(0.0)
}

fn min_content_width(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st_override: Option<&ComputedStyle>,
    ctx: &BuildCtx<'_>,
    avail_w: f32,
    depth: usize,
) -> f32 {
    if depth > MAX_LAYOUT_DEPTH {
        return 0.0;
    }
    let raw_st = st_override.unwrap_or(&styles[id.0]);
    let st_pad = with_resolved_padding(raw_st, avail_w);
    let st = st_pad.as_ref();
    let pad_b = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    if let Some(w) = intrinsic_leaf_width(doc, styles, id, st, avail_w, pad_b, ctx) {
        return w;
    }
    if !st.white_space.allows_wrap() {
        return intrinsic_width_inner(doc, styles, id, st_override, ctx, avail_w, depth).0;
    }
    let ch_ids = layout_children(doc, styles, id);
    let content_w = if st.display.is_flex() && st.flex_dir == FlexDirection::Row {
        let mut acc = 0.0f32;
        let mut cnt = 0usize;
        let push_w = |acc: &mut f32, cnt: &mut usize, w: f32| {
            if st.flex_wrap {
                *acc = acc.max(w);
            } else {
                *acc += w;
            }
            *cnt += 1;
        };
        let add_pseudo = |pst: &ComputedStyle, ptext: &str, acc: &mut f32, cnt: &mut usize| {
            if matches!(pst.position, Position::Absolute | Position::Fixed) {
                return;
            }
            let mx = (if pst.margin_auto_left { 0.0 } else { pst.margin.left.max(0.0) })
                + (if pst.margin_auto_right { 0.0 } else { pst.margin.right.max(0.0) });
            let pw = pseudo_flex_width(pst, ptext, avail_w, ctx.metrics, None, false);
            push_w(acc, cnt, pw + mx);
        };
        if let Some((pst, ptext)) = ctx
            .pseudos
            .and_then(|p| p.before.get(&id))
            .and_then(|ps| pseudo_visible_content(ps).map(|s| (ps.as_ref(), s)))
        {
            add_pseudo(pst, ptext, &mut acc, &mut cnt);
        }
        for &c in &ch_ids {
            match &doc.nodes[c.0].kind {
                NodeKind::Element(_) => {
                    let cst_cow = resolve_child_style(doc, styles, c, st, ctx);
                    let cst = cst_cow.as_ref();
                    if cst.display == Display::None
                        || matches!(cst.position, Position::Absolute | Position::Fixed)
                    {
                        continue;
                    }
                    let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left.max(0.0) })
                        + (if cst.margin_auto_right { 0.0 } else { cst.margin.right.max(0.0) });
                    let cpad = resolve_padding_edges(cst, avail_w);
                    let cpb = cpad.left + cpad.right + cst.border_width.left + cst.border_width.right;
                    let cw = if let Some(expr) = cst.width_calc().filter(|e| !e.has_pct()) {
                        let px = expr.eval(avail_w);
                        if cst.box_sizing_border { px.max(cpb) } else { px + cpb }
                    } else {
                        match cst.width {
                            SizeVal::Px(px) => if cst.box_sizing_border { px.max(cpb) } else { px + cpb },
                            _ => min_content_width(doc, styles, c, cst_cow.owned_override(), ctx, avail_w, depth + 1),
                        }
                    };
                    push_w(&mut acc, &mut cnt, cw + mx);
                }
                NodeKind::Text(t) => {
                    let tst = text_node_raw_style(doc, styles, c, st);
                    let w = min_text_word_width(t, tst, ctx.metrics);
                    if w > 0.0 {
                        push_w(&mut acc, &mut cnt, w);
                    }
                }
                _ => {}
            }
        }
        if let Some((pst, ptext)) = ctx
            .pseudos
            .and_then(|p| p.after.get(&id))
            .and_then(|ps| pseudo_visible_content(ps).map(|s| (ps.as_ref(), s)))
        {
            add_pseudo(pst, ptext, &mut acc, &mut cnt);
        }
        if st.flex_wrap {
            acc
        } else {
            acc + st.col_gap * cnt.saturating_sub(1) as f32
        }
    } else {
        let mut max_w = 0.0f32;
        for &c in &ch_ids {
            match &doc.nodes[c.0].kind {
                NodeKind::Text(t) => {
                    let tst = text_node_raw_style(doc, styles, c, st);
                    max_w = max_w.max(min_text_word_width(t, tst, ctx.metrics));
                }
                NodeKind::Element(_) => {
                    let cst_cow = resolve_child_style(doc, styles, c, st, ctx);
                    let cst = cst_cow.as_ref();
                    if cst.display == Display::None
                        || matches!(cst.position, Position::Absolute | Position::Fixed)
                    {
                        continue;
                    }
                    let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left.max(0.0) })
                        + (if cst.margin_auto_right { 0.0 } else { cst.margin.right.max(0.0) });
                    let cpad = resolve_padding_edges(cst, avail_w);
                    let cpb = cpad.left + cpad.right + cst.border_width.left + cst.border_width.right;
                    let cw = if let Some(expr) = cst.width_calc().filter(|e| !e.has_pct()) {
                        let px = expr.eval(avail_w);
                        if cst.box_sizing_border { px.max(cpb) } else { px + cpb }
                    } else {
                        match cst.width {
                            SizeVal::Px(px) => if cst.box_sizing_border { px.max(cpb) } else { px + cpb },
                            _ => min_content_width(doc, styles, c, cst_cow.owned_override(), ctx, avail_w, depth + 1),
                        }
                    };
                    max_w = max_w.max(cw + mx);
                }
                _ => {}
            }
        }
        max_w
    };
    (content_w + pad_b).min(avail_w.max(pad_b))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn layout_flex_item(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    parent_st: &ComputedStyle,
    item: &FlexItem<'_>,
    item_w: f32,
    basis_h: Option<f32>,
    stretch_h: Option<f32>,
    avail_h: Option<f32>,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    depth: usize,
) -> Box<LayoutBox> {
    match item {
        FlexItem::Text(tid, text) => {
            let tst = text_node_style(doc, styles, *tid, parent_st);
            let (thref, tlink) = if let Some((h, n)) = contents_ancestor_link(doc, styles, *tid) {
                (Some(h), Some(n))
            } else {
                (link_href, link_node)
            };
            let (tw, _) = ctx.metrics.measure(text, tst.font_size, tst.font_weight, tst.font_italic, tst.font_mono, &tst.font_family);
            let lh = tst.font_size * tst.line_height;
            let needs_wrap = (tw > item_w && item_w > 0.0 && tst.white_space.allows_wrap())
                || (tst.white_space.preserves_newlines() && text.contains('\n'));
            if needs_wrap {
                let wrap_w = if item_w > 0.0 { item_w } else { tw };
                let inline_items = [InlineItem::Text {
                    node: *tid,
                    text: text.clone(),
                    style: tst.clone(),
                    link_href: thref.map(String::from),
                    link_node: tlink,
                }];
                let mut runs = Vec::new();
                let (wrapped_h, _) = wrap_inline_items(
                    &inline_items,
                    0.0,
                    0.0,
                    wrap_w,
                    &[],
                    parent_st.text_align,
                    None,
                    ctx.metrics,
                    &mut runs,
                );
                let box_w = if item_w > 0.0 {
                    item_w
                } else {
                    runs.iter().map(|r| r.rect.x + r.rect.w).fold(0.0f32, f32::max)
                };
                let mut container = LayoutBox::leaf(
                    *tid,
                    RectF { x: 0.0, y: 0.0, w: box_w, h: wrapped_h.max(lh) },
                    tst,
                    BoxKind::Container,
                );
                container.children = runs;
                Box::new(container)
            } else {
                Box::new(LayoutBox::leaf(
                    *tid,
                    RectF { x: 0.0, y: 0.0, w: tw, h: lh },
                    tst,
                    BoxKind::TextRun {
                        text: text.clone(),
                        link_href: thref.map(String::from),
                        link_node: tlink,
                    },
                ))
            }
        }
        FlexItem::Pseudo(host, pst, text) => {
            let mut tmp = pst.clone();
            tmp.width = SizeVal::Px(item_w.max(0.0));
            if let Some(r) = tmp.rare.as_deref_mut() { r.width_calc = None; }
            tmp.min_width = SizeVal::Auto;
            if let Some(r) = tmp.rare.as_deref_mut() { r.min_width_calc = None; }
            tmp.max_width = SizeVal::Auto;
            if let Some(r) = tmp.rare.as_deref_mut() { r.max_width_calc = None; }
            tmp.box_sizing_border = true;
            let mut b = Box::new(build_pseudo_box(
                *host,
                &tmp,
                text,
                0.0,
                0.0,
                item_w.max(0.0),
                avail_h,
                link_href,
                link_node,
                ctx.metrics,
            ));
            b.style = Rc::new((**pst).clone());
            b
        }
        FlexItem::Elem(cid, cst_cow) => {
            let cst = cst_cow.as_ref();
            let pad_x = cst.padding.left + cst.padding.right + cst.border_width.left + cst.border_width.right;
            let mut tmp = Box::new(cst.clone());
            tmp.width = SizeVal::Px(if cst.box_sizing_border {
                item_w.max(0.0)
            } else {
                (item_w - pad_x).max(0.0)
            });
            if let Some(r) = tmp.rare.as_deref_mut() { r.width_calc = None; }
            tmp.min_width = SizeVal::Auto;
            if let Some(r) = tmp.rare.as_deref_mut() { r.min_width_calc = None; }
            tmp.max_width = SizeVal::Auto;
            if let Some(r) = tmp.rare.as_deref_mut() { r.max_width_calc = None; }
            if let Some(sh) = stretch_h {
                let pad_y = cst.padding.top + cst.padding.bottom + cst.border_width.top + cst.border_width.bottom;
                let h_val = if cst.box_sizing_border {
                    sh.max(pad_y)
                } else {
                    (sh - pad_y).max(0.0)
                };
                tmp.height = SizeVal::Px(h_val);
                if let Some(r) = tmp.rare.as_deref_mut() { r.height_calc = None; }
            } else if let Some(bh) = basis_h {
                let pad_y = cst.padding.top + cst.padding.bottom + cst.border_width.top + cst.border_width.bottom;
                let h_val = if !cst.box_sizing_border
                    && (matches!(cst.flex_basis, SizeVal::Pct(_))
                        || cst.flex_basis_calc().is_some_and(CalcExpr::has_pct))
                {
                    (bh - pad_y).max(0.0)
                } else {
                    bh.max(0.0)
                };
                tmp.height = SizeVal::Px(h_val);
                if let Some(r) = tmp.rare.as_deref_mut() { r.height_calc = None; }
            }
            let mut b = layout_block(doc, styles, *cid, &tmp, 0.0, 0.0, item_w.max(0.0), avail_h, cb, vp, link_href, link_node, ctx, depth);
            b.style = Rc::new(cst.clone());
            b
        }
    }
}

fn flex_item_width_bounds(cst: &ComputedStyle, iw: f32) -> (f32, f32) {
    let pad_b = cst.padding.left + cst.padding.right + cst.border_width.left + cst.border_width.right;
    let min_w = resolve_opt_len_calc(cst.min_width, cst.min_width_calc(), Some(iw))
        .map_or(0.0, |mn| {
            if cst.box_sizing_border
                || matches!(cst.min_width, SizeVal::Pct(_))
                || cst.min_width_calc().is_some_and(CalcExpr::has_pct)
            {
                mn.max(0.0)
            } else {
                (mn + pad_b).max(0.0)
            }
        });
    let max_w = resolve_opt_len_calc(cst.max_width, cst.max_width_calc(), Some(iw))
        .map_or(f32::INFINITY, |mw| {
            let v = if cst.box_sizing_border
                || matches!(cst.max_width, SizeVal::Pct(_))
                || cst.max_width_calc().is_some_and(CalcExpr::has_pct)
            {
                mw.max(0.0)
            } else {
                (mw + pad_b).max(0.0)
            };
            v.max(min_w)
        });
    (min_w, max_w)
}

fn flex_item_height_bounds(cst: &ComputedStyle, avail_h: Option<f32>) -> (f32, f32) {
    let pad_y = cst.padding.top + cst.padding.bottom + cst.border_width.top + cst.border_width.bottom;
    let min_h = resolve_opt_len_calc(cst.min_height, cst.min_height_calc(), avail_h)
        .map_or(0.0, |mn| {
            if cst.box_sizing_border
                || matches!(cst.min_height, SizeVal::Pct(_))
                || cst.min_height_calc().is_some_and(CalcExpr::has_pct)
            {
                mn.max(0.0)
            } else {
                (mn + pad_y).max(0.0)
            }
        });
    let max_h = resolve_opt_len_calc(cst.max_height, cst.max_height_calc(), avail_h)
        .map_or(f32::INFINITY, |mw| {
            let v = if cst.box_sizing_border
                || matches!(cst.max_height, SizeVal::Pct(_))
                || cst.max_height_calc().is_some_and(CalcExpr::has_pct)
            {
                mw.max(0.0)
            } else {
                (mw + pad_y).max(0.0)
            };
            v.max(min_h)
        });
    (min_h, max_h)
}

fn flex_base_width(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    parent_st: &ComputedStyle,
    item: &FlexItem<'_>,
    iw: f32,
    ctx: &BuildCtx<'_>,
) -> f32 {
    match item {
        FlexItem::Text(tid, s) => {
            let tst = text_node_raw_style(doc, styles, *tid, parent_st);
            let tw = if tst.white_space.preserves_newlines() && s.contains('\n') {
                measure_max_line_width(s, tst, ctx.metrics)
            } else {
                ctx.metrics
                    .measure(
                        s,
                        tst.font_size,
                        tst.font_weight,
                        tst.font_italic,
                        tst.font_mono,
                        &tst.font_family,
                    )
                    .0
            };
            tw.min(iw)
        }
        FlexItem::Pseudo(_, pst, s) => {
            pseudo_flex_width(pst, s, iw, ctx.metrics, None, true)
        }
        FlexItem::Elem(cid, cst_cow) => {
            let cst = cst_cow.as_ref();
            let pad_b = cst.padding.left + cst.padding.right + cst.border_width.left + cst.border_width.right;
            let mut w = if cst.flex_basis_calc().is_some() || !matches!(cst.flex_basis, SizeVal::Auto) {
                let raw = resolve_len_calc(cst.flex_basis, cst.flex_basis_calc(), iw).unwrap_or(0.0);
                if cst.box_sizing_border || matches!(cst.flex_basis, SizeVal::Pct(_)) || cst.flex_basis_calc().is_some_and(CalcExpr::has_pct) {
                    raw.max(pad_b)
                } else {
                    raw + pad_b
                }
            } else if let Some(expr) = cst.width_calc() {
                let px = expr.eval(iw);
                if cst.box_sizing_border || expr.has_pct() {
                    px.max(pad_b)
                } else {
                    px + pad_b
                }
            } else {
                match cst.width {
                    SizeVal::Px(px) => {
                        if cst.box_sizing_border {
                            px.max(pad_b)
                        } else {
                            px + pad_b
                        }
                    }
                    SizeVal::Pct(p) => (iw * p / 100.0).max(pad_b),
                    SizeVal::Auto => {
                        intrinsic_width_inner(doc, styles, *cid, cst_cow.owned_override(), ctx, iw, 0).0
                    }
                }
            };
            let (min_w, max_w) = flex_item_width_bounds(cst, iw);
            w = w.min(max_w).max(min_w);
            w.max(0.0)
        }
    }
}

fn flex_item_auto_min_width(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    parent_st: &ComputedStyle,
    item: &FlexItem<'_>,
    iw: f32,
    ctx: &BuildCtx<'_>,
    depth: usize,
) -> f32 {
    match item {
        FlexItem::Elem(cid, cst_cow) => {
            let cst = cst_cow.as_ref();
            if !matches!(cst.min_width, SizeVal::Auto)
                || cst.min_width_calc().is_some()
                || cst.overflow_x != Overflow::Visible
                || cst.flex_shrink <= 0.0
            {
                return 0.0;
            }
            let content_min = if !cst.white_space.allows_wrap() {
                intrinsic_width_inner(doc, styles, *cid, cst_cow.owned_override(), ctx, iw, depth + 1).0
            } else {
                min_content_width(doc, styles, *cid, cst_cow.owned_override(), ctx, iw, depth + 1)
            };
            let pad_b = cst.padding.left
                + cst.padding.right
                + cst.border_width.left
                + cst.border_width.right;
            let spec_w = resolve_opt_len_calc(cst.width, cst.width_calc(), Some(iw)).map(|w| {
                if cst.box_sizing_border
                    || matches!(cst.width, SizeVal::Pct(_))
                    || cst.width_calc().is_some_and(CalcExpr::has_pct)
                {
                    w.max(pad_b)
                } else {
                    w + pad_b
                }
            });
            let raw = match spec_w {
                Some(sw) => content_min.min(sw),
                None => content_min,
            };
            let (_, max_w) = flex_item_width_bounds(cst, iw);
            raw.min(max_w).max(0.0)
        }
        FlexItem::Pseudo(_, pst, s) => {
            if !matches!(pst.min_width, SizeVal::Auto)
                || pst.min_width_calc().is_some()
                || pst.overflow_x != Overflow::Visible
                || pst.flex_shrink <= 0.0
                || pst.white_space != WhiteSpace::NoWrap
            {
                return 0.0;
            }
            let pad_b = pst.padding.left
                + pst.padding.right
                + pst.border_width.left
                + pst.border_width.right;
            let (tw, _) = ctx.metrics.measure(
                s,
                pst.font_size,
                pst.font_weight,
                pst.font_italic,
                pst.font_mono,
                &pst.font_family,
            );
            let content_min = tw + pad_b;
            let spec_w = resolve_opt_len_calc(pst.width, pst.width_calc(), Some(iw)).map(|w| {
                if pst.box_sizing_border
                    || matches!(pst.width, SizeVal::Pct(_))
                    || pst.width_calc().is_some_and(CalcExpr::has_pct)
                {
                    w.max(pad_b)
                } else {
                    w + pad_b
                }
            });
            let raw = match spec_w {
                Some(sw) => content_min.min(sw),
                None => content_min,
            };
            let (_, max_w) = flex_item_width_bounds(pst, iw);
            raw.min(max_w).max(0.0)
        }
        FlexItem::Text(tid, text) => {
            let tst = text_node_raw_style(doc, styles, *tid, parent_st);
            if tst.white_space != WhiteSpace::NoWrap {
                return 0.0;
            }
            ctx.metrics
                .measure(
                    text,
                    tst.font_size,
                    tst.font_weight,
                    tst.font_italic,
                    tst.font_mono,
                    &tst.font_family,
                )
                .0
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_flex(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    ix: f32,
    iy: f32,
    iw: f32,
    avail_h: Option<f32>,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    before_pseudo: Option<(&ComputedStyle, &str)>,
    after_pseudo: Option<(&ComputedStyle, &str)>,
    out: &mut Vec<LayoutBox>,
    deferred_abs: &mut Vec<NodeId>,
    depth: usize,
) -> f32 {
    let mut items = Vec::new();
    if let Some((pst, ptext)) = before_pseudo {
        let mut p_owned = pst.clone();
        if !p_owned.padding_pct.is_zero() {
            p_owned.padding = resolve_padding_edges(&p_owned, iw);
            p_owned.padding_pct = Edges::default();
        }
        items.push(FlexItem::Pseudo(id, Box::new(p_owned), ptext.to_string()));
    }
    for c in layout_children(doc, styles, id) {
        match &doc.nodes[c.0].kind {
            NodeKind::Text(t) => {
                let tst = text_node_raw_style(doc, styles, c, st);
                let s = normalize_ws(t, tst.white_space);
                if !s.trim().is_empty() {
                    let kept = if tst.white_space.preserves_spaces() {
                        s
                    } else if tst.white_space.preserves_newlines() {
                        s.trim_matches(' ').to_string()
                    } else {
                        s.trim().to_string()
                    };
                    items.push(FlexItem::Text(c, kept));
                }
            }
            NodeKind::Element(_) => {
                let mut cst = resolve_child_style(doc, styles, c, st, ctx);
                if cst.display == Display::None {
                    continue;
                }
                if matches!(cst.position, Position::Absolute | Position::Fixed) {
                    deferred_abs.push(c);
                    continue;
                }
                if !cst.padding_pct.is_zero() {
                    let mut owned = Box::new(cst.as_ref().clone());
                    owned.padding = resolve_padding_edges(&owned, iw);
                    owned.padding_pct = Edges::default();
                    cst = ResolvedStyle::Owned(owned);
                }
                items.push(FlexItem::Elem(c, cst));
            }
            _ => {}
        }
    }
    if let Some((pst, ptext)) = after_pseudo {
        let mut p_owned = pst.clone();
        if !p_owned.padding_pct.is_zero() {
            p_owned.padding = resolve_padding_edges(&p_owned, iw);
            p_owned.padding_pct = Edges::default();
        }
        items.push(FlexItem::Pseudo(id, Box::new(p_owned), ptext.to_string()));
    }
    if items.is_empty() {
        return 0.0;
    }

    items.sort_by_key(|it| match it {
        FlexItem::Elem(_, cst) => cst.order,
        FlexItem::Pseudo(_, pst, _) => pst.order,
        FlexItem::Text(_, _) => 0,
    });

    if st.flex_dir == FlexDirection::Column {
        layout_flex_column(
            doc, styles, st, &items, ix, iy, iw, avail_h, cb, vp, link_href, link_node, ctx, out, depth,
        )
    } else {
        layout_flex_row(
            doc, styles, st, &items, ix, iy, iw, avail_h, cb, vp, link_href, link_node, ctx, out, depth,
        )
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn layout_flex_column(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    st: &ComputedStyle,
    items: &[FlexItem<'_>],
    ix: f32,
    iy: f32,
    iw: f32,
    avail_h: Option<f32>,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    out: &mut Vec<LayoutBox>,
    depth: usize,
) -> f32 {
    {
        let mut boxes = Vec::with_capacity(items.len());
        let mut grows = Vec::with_capacity(items.len());
        let mut shrinks = Vec::with_capacity(items.len());
        let mut item_ws = Vec::with_capacity(items.len());
        let mut col_margins: Vec<(f32, f32, f32, f32, bool, bool)> = Vec::with_capacity(items.len());
        for item in items {
            let (ml, mr, mt, mb, auto_l, auto_r) = match item {
                FlexItem::Elem(_, cst) => (
                    if cst.margin_auto_left { 0.0 } else { cst.margin.left },
                    if cst.margin_auto_right { 0.0 } else { cst.margin.right },
                    cst.margin.top,
                    cst.margin.bottom,
                    cst.margin_auto_left,
                    cst.margin_auto_right,
                ),
                FlexItem::Pseudo(_, pst, _) => (
                    if pst.margin_auto_left { 0.0 } else { pst.margin.left },
                    if pst.margin_auto_right { 0.0 } else { pst.margin.right },
                    pst.margin.top,
                    pst.margin.bottom,
                    pst.margin_auto_left,
                    pst.margin_auto_right,
                ),
                FlexItem::Text(_, _) => (0.0, 0.0, 0.0, 0.0, false, false),
            };
            let avail_item_w = (iw - ml - mr).max(0.0);
            let (grow, shrink, item_w, basis_h) = match item {
                FlexItem::Text(_, _) => (
                    0.0,
                    1.0,
                    flex_base_width(doc, styles, st, item, avail_item_w, ctx),
                    None,
                ),
                FlexItem::Pseudo(_, pst, _) => (
                    pst.flex_grow.max(0.0),
                    pst.flex_shrink.max(0.0),
                    flex_base_width(doc, styles, st, item, avail_item_w, ctx),
                    None,
                ),
                FlexItem::Elem(_, cst) => {
                    let al = cst.align_self.unwrap_or(st.align);
                    let w = if cst.width_calc().is_none()
                        && matches!(cst.width, SizeVal::Auto)
                        && al == AlignItems::Stretch
                        && !auto_l
                        && !auto_r
                    {
                        let (mn, mx) = flex_item_width_bounds(cst, iw);
                        avail_item_w.min(mx).max(mn)
                    } else {
                        flex_base_width(doc, styles, st, item, iw, ctx)
                    };
                    let bh = if cst.flex_basis_calc().is_some() || !matches!(cst.flex_basis, SizeVal::Auto) {
                        resolve_opt_len_calc(cst.flex_basis, cst.flex_basis_calc(), avail_h)
                    } else {
                        None
                    };
                    (cst.flex_grow.max(0.0), cst.flex_shrink.max(0.0), w, bh)
                }
            };
            let b = *layout_flex_item(doc, styles, st, item, item_w, basis_h, None, avail_h, cb, vp, link_href, link_node, ctx, depth);
            grows.push(grow);
            shrinks.push(shrink);
            item_ws.push(item_w);
            col_margins.push((ml, mr, mt, mb, auto_l, auto_r));
            boxes.push(b);
        }
        let gap_total = st.row_gap * boxes.len().saturating_sub(1) as f32;
        let margin_y_total: f32 = col_margins.iter().map(|m| m.2 + m.3).sum();
        let used_h: f32 = boxes.iter().map(|b| b.rect.h).sum::<f32>() + margin_y_total;
        let mut free_h = if let Some(h) = avail_h {
            let overflow_h = (used_h + gap_total - h).max(0.0);
            if overflow_h > 0.0 {
                let base_h: Vec<f32> = boxes.iter().map(|b| b.rect.h).collect();
                let mut target_h = base_h.clone();
                let mut frozen: Vec<bool> = shrinks.iter().map(|&s| s <= 0.0).collect();
                for _ in 0..boxes.len().max(1) {
                    let frozen_sum: f32 = target_h
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| frozen[i])
                        .map(|(_, &v)| v)
                        .sum();
                    let unfrozen_base: f32 = base_h
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| !frozen[i])
                        .map(|(_, &v)| v)
                        .sum();
                    let rem_ov = (frozen_sum + unfrozen_base + margin_y_total + gap_total - h).max(0.0);
                    let sw: f32 = base_h
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| !frozen[i])
                        .map(|(i, &bh)| shrinks[i] * bh)
                        .sum();
                    if rem_ov <= 0.0 || sw <= 0.0 {
                        for i in 0..boxes.len() {
                            if !frozen[i] {
                                target_h[i] = base_h[i];
                            }
                        }
                        break;
                    }
                    let mut clamped = false;
                    for i in 0..boxes.len() {
                        if frozen[i] {
                            continue;
                        }
                        let bh = base_h[i];
                        let cand = (bh - rem_ov * (shrinks[i] * bh) / sw).max(0.0);
                        let (min_h, _) = flex_item_height_bounds(&boxes[i].style, avail_h);
                        if cand < min_h {
                            target_h[i] = min_h.min(bh);
                            frozen[i] = true;
                            clamped = true;
                        } else {
                            target_h[i] = cand;
                        }
                    }
                    if !clamped {
                        break;
                    }
                }
                for (i, (b, th)) in boxes.iter_mut().zip(target_h).enumerate() {
                    let old_h = b.rect.h;
                    if (th - old_h).abs() > 0.5 && matches!(items[i], FlexItem::Elem(_, _)) {
                        *b = *layout_flex_item(
                            doc, styles, st, &items[i], item_ws[i], None, Some(th), avail_h, cb, vp,
                            link_href, link_node, ctx, depth,
                        );
                    }
                    if (b.rect.h - th).abs() > 1e-4 {
                        b.rect.h = th;
                    }
                    if (b.rect.h - old_h).abs() > 1e-4 {
                        refresh_sticky_bounds_on_resize(b);
                    }
                }
                0.0
            } else {
                (h - used_h - gap_total).max(0.0)
            }
        } else {
            0.0
        };
        let grow_sum: f32 = grows.iter().sum();
        if grow_sum > 0.0 && free_h > 0.0 {
            let base_h: Vec<f32> = boxes.iter().map(|b| b.rect.h).collect();
            let mut target_h = base_h.clone();
            let mut frozen: Vec<bool> = grows.iter().map(|&g| g <= 0.0).collect();
            let total_cap = avail_h.unwrap_or(used_h + gap_total + free_h);
            for _ in 0..boxes.len().max(1) {
                let frozen_sum: f32 = target_h
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| frozen[i])
                    .map(|(_, &v)| v)
                    .sum();
                let unfrozen_base: f32 = base_h
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| !frozen[i])
                    .map(|(_, &v)| v)
                    .sum();
                let rem_free = (total_cap - frozen_sum - unfrozen_base - margin_y_total - gap_total).max(0.0);
                let gs: f32 = grows
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| !frozen[i])
                    .map(|(_, &g)| g)
                    .sum();
                if rem_free <= 0.0 || gs <= 0.0 {
                    for i in 0..boxes.len() {
                        if !frozen[i] {
                            target_h[i] = base_h[i];
                        }
                    }
                    break;
                }
                let mut clamped = false;
                for i in 0..boxes.len() {
                    if frozen[i] {
                        continue;
                    }
                    let bh = base_h[i];
                    let cand = bh + rem_free * grows[i] / gs;
                    let (_, max_h) = flex_item_height_bounds(&boxes[i].style, avail_h);
                    if cand > max_h {
                        target_h[i] = max_h.max(bh);
                        frozen[i] = true;
                        clamped = true;
                    } else {
                        target_h[i] = cand;
                    }
                }
                if !clamped {
                    break;
                }
            }
            for (i, (b, th)) in boxes.iter_mut().zip(target_h).enumerate() {
                let old_h = b.rect.h;
                if (th - old_h).abs() > 0.5 && matches!(items[i], FlexItem::Elem(_, _)) {
                    *b = *layout_flex_item(
                        doc, styles, st, &items[i], item_ws[i], None, Some(th), avail_h, cb, vp,
                        link_href, link_node, ctx, depth,
                    );
                }
                if (b.rect.h - th).abs() > 1e-4 {
                    b.rect.h = th;
                }
                if (b.rect.h - old_h).abs() > 1e-4 {
                    refresh_sticky_bounds_on_resize(b);
                }
            }
            let after_used: f32 = boxes.iter().map(|b| b.rect.h).sum::<f32>() + margin_y_total;
            free_h = (total_cap - after_used - gap_total).max(0.0);
        }
        let (mut cy, extra_gap) = match st.justify {
            JustifyContent::Start => (iy, st.row_gap),
            JustifyContent::Center => (iy + free_h * 0.5, st.row_gap),
            JustifyContent::End => (iy + free_h, st.row_gap),
            JustifyContent::SpaceBetween if boxes.len() > 1 => (iy, st.row_gap + free_h / (boxes.len() - 1) as f32),
            JustifyContent::SpaceAround => {
                let eg = free_h / boxes.len() as f32;
                (iy + eg * 0.5, st.row_gap + eg)
            }
            _ => (iy, st.row_gap),
        };
        for (i, mut b) in boxes.into_iter().enumerate() {
            let (ml, mr, mt, mb, auto_l, auto_r) = col_margins[i];
            let avail_item_w = (iw - ml - mr).max(0.0);
            let align = b.style.align_self.unwrap_or(st.align);
            let mut stretched_w = false;
            if align == AlignItems::Stretch
                && !auto_l
                && !auto_r
                && b.style.width_calc().is_none()
                && matches!(b.style.width, SizeVal::Auto)
            {
                let (mn, mx) = flex_item_width_bounds(&b.style, iw);
                let target_w = avail_item_w.min(mx).max(mn);
                if (b.rect.w - target_w).abs() > 1e-4 {
                    b.rect.w = target_w;
                    stretched_w = true;
                }
            }
            let dx = if auto_l && auto_r {
                ((iw - b.rect.w) * 0.5).max(0.0)
            } else if auto_l {
                (iw - b.rect.w - mr).max(0.0)
            } else if auto_r {
                ml
            } else {
                match align {
                    AlignItems::Center => ml + (avail_item_w - b.rect.w) * 0.5,
                    AlignItems::End => iw - mr - b.rect.w,
                    _ => ml,
                }
            };
            cy += mt;
            let (ox, oy) = (b.rect.x, b.rect.y);
            shift_box(&mut b, ix + dx - ox, cy - oy);
            if stretched_w {
                refresh_sticky_bounds_on_resize(&mut b);
            }
            cy += b.rect.h + mb + extra_gap;
            out.push(b);
        }
        return (cy - iy - extra_gap).max(0.0);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn layout_flex_row(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    st: &ComputedStyle,
    items: &[FlexItem<'_>],
    ix: f32,
    iy: f32,
    iw: f32,
    avail_h: Option<f32>,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    out: &mut Vec<LayoutBox>,
    depth: usize,
) -> f32 {
    let col_gap = st.col_gap;
    let base_widths: Vec<f32> = items
        .iter()
        .map(|it| flex_base_width(doc, styles, st, it, iw, ctx))
        .collect();
    let item_margins: Vec<(f32, f32, bool, bool)> = items
        .iter()
        .map(|it| match it {
            FlexItem::Elem(_, cst) => (
                if cst.margin_auto_left { 0.0 } else { cst.margin.left },
                if cst.margin_auto_right { 0.0 } else { cst.margin.right },
                cst.margin_auto_left,
                cst.margin_auto_right,
            ),
            FlexItem::Pseudo(_, pst, _) => (
                if pst.margin_auto_left { 0.0 } else { pst.margin.left },
                if pst.margin_auto_right { 0.0 } else { pst.margin.right },
                pst.margin_auto_left,
                pst.margin_auto_right,
            ),
            FlexItem::Text(_, _) => (0.0, 0.0, false, false),
        })
        .collect();

    let mut lines: Vec<Vec<(usize, f32)>> = Vec::new();
    if st.flex_wrap {
        let mut cur_line = Vec::new();
        let mut cur_w = 0.0f32;
        for (i, &bw) in base_widths.iter().enumerate() {
            let (ml, mr, _, _) = item_margins[i];
            let outer_w = bw + ml + mr;
            let add_w = if cur_line.is_empty() { outer_w } else { col_gap + outer_w };
            if !cur_line.is_empty() && cur_w + add_w > iw {
                lines.push(std::mem::take(&mut cur_line));
                cur_w = outer_w;
            } else {
                cur_w += add_w;
            }
            cur_line.push((i, bw));
        }
        if !cur_line.is_empty() {
            lines.push(cur_line);
        }
    } else {
        lines.push(base_widths.into_iter().enumerate().collect());
    }

    let min_row_h = if !st.flex_wrap { avail_h.unwrap_or(0.0) } else { 0.0 };
    let mut cy = iy;
    for (li, line_spec) in lines.into_iter().enumerate() {
        if li > 0 {
            cy += st.row_gap;
        }
        let line_gap_total = col_gap * line_spec.len().saturating_sub(1) as f32;
        let line_margin_total: f32 = line_spec
            .iter()
            .map(|&(i, _)| item_margins[i].0 + item_margins[i].1)
            .sum();
        let fixed_overhead = line_gap_total + line_margin_total;
        let base_sum: f32 = line_spec.iter().map(|&(_, bw)| bw).sum();
        let overflow = (base_sum + fixed_overhead - iw).max(0.0);
        let grow_free = (iw - base_sum - fixed_overhead).max(0.0);

        let line_len = line_spec.len();
        let mut target_ws: Vec<f32> = line_spec.iter().map(|&(_, bw)| bw).collect();
        let line_meta: Vec<(f32, f32, f32, f32)> = line_spec
            .iter()
            .map(|&(i, _)| match &items[i] {
                FlexItem::Elem(_, cst) => {
                    let (mut mn, mx) = flex_item_width_bounds(cst.as_ref(), iw);
                    if overflow > 0.0 {
                        let auto_mn = flex_item_auto_min_width(doc, styles, st, &items[i], iw, ctx, depth);
                        mn = mn.max(auto_mn).min(mx);
                    }
                    (cst.flex_grow.max(0.0), cst.flex_shrink.max(0.0), mn, mx)
                }
                FlexItem::Pseudo(_, pst, _) => {
                    let (mut mn, mx) = flex_item_width_bounds(pst, iw);
                    if overflow > 0.0 {
                        let auto_mn = flex_item_auto_min_width(doc, styles, st, &items[i], iw, ctx, depth);
                        mn = mn.max(auto_mn).min(mx);
                    }
                    (pst.flex_grow.max(0.0), pst.flex_shrink.max(0.0), mn, mx)
                }
                FlexItem::Text(_, _) => {
                    let auto_mn = if overflow > 0.0 {
                        flex_item_auto_min_width(doc, styles, st, &items[i], iw, ctx, depth)
                    } else {
                        0.0
                    };
                    (0.0, 1.0, auto_mn, f32::INFINITY)
                }
            })
            .collect();

        if overflow > 0.0 {
            let mut frozen: Vec<bool> = line_meta.iter().map(|&(_, s, _, _)| s <= 0.0).collect();
            for _ in 0..line_len.max(1) {
                let frozen_sum: f32 = target_ws
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| frozen[k])
                    .map(|(_, &w)| w)
                    .sum();
                let unfrozen_base: f32 = line_spec
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| !frozen[k])
                    .map(|(_, &(_, bw))| bw)
                    .sum();
                let rem_ov = (frozen_sum + unfrozen_base + fixed_overhead - iw).max(0.0);
                let sw: f32 = line_spec
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| !frozen[k])
                    .map(|(k, &(_, bw))| line_meta[k].1 * bw)
                    .sum();
                if rem_ov <= 0.0 || sw <= 0.0 {
                    for k in 0..line_len {
                        if !frozen[k] {
                            target_ws[k] = line_spec[k].1;
                        }
                    }
                    break;
                }
                let mut clamped = false;
                for k in 0..line_len {
                    if frozen[k] {
                        continue;
                    }
                    let bw = line_spec[k].1;
                    let s = line_meta[k].1;
                    let min_w = line_meta[k].2;
                    let cand = (bw - rem_ov * (s * bw) / sw).max(0.0);
                    if cand < min_w {
                        target_ws[k] = min_w.min(bw);
                        frozen[k] = true;
                        clamped = true;
                    } else {
                        target_ws[k] = cand;
                    }
                }
                if !clamped {
                    break;
                }
            }
        } else if grow_free > 0.0 {
            let mut frozen: Vec<bool> = line_meta.iter().map(|&(g, _, _, _)| g <= 0.0).collect();
            for _ in 0..line_len.max(1) {
                let frozen_sum: f32 = target_ws
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| frozen[k])
                    .map(|(_, &w)| w)
                    .sum();
                let unfrozen_base: f32 = line_spec
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| !frozen[k])
                    .map(|(_, &(_, bw))| bw)
                    .sum();
                let rem_free = (iw - frozen_sum - unfrozen_base - fixed_overhead).max(0.0);
                let gs: f32 = line_meta
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| !frozen[k])
                    .map(|(_, &(g, _, _, _))| g)
                    .sum();
                if rem_free <= 0.0 || gs <= 0.0 {
                    for k in 0..line_len {
                        if !frozen[k] {
                            target_ws[k] = line_spec[k].1;
                        }
                    }
                    break;
                }
                let mut clamped = false;
                for k in 0..line_len {
                    if frozen[k] {
                        continue;
                    }
                    let bw = line_spec[k].1;
                    let g = line_meta[k].0;
                    let max_w = line_meta[k].3;
                    let cand = bw + rem_free * g / gs;
                    if cand > max_w {
                        target_ws[k] = max_w.max(bw);
                        frozen[k] = true;
                        clamped = true;
                    } else {
                        target_ws[k] = cand;
                    }
                }
                if !clamped {
                    break;
                }
            }
        }

        let mut boxes = Vec::with_capacity(line_len);
        for (k, &(i, _)) in line_spec.iter().enumerate() {
            let initial_stretch_h = if !st.flex_wrap {
                avail_h.filter(|&h| h > 0.0).and_then(|def_h| match &items[i] {
                    FlexItem::Elem(_, cst) => {
                        let align = cst.align_self.unwrap_or(st.align);
                        if align == AlignItems::Stretch
                            && cst.height_calc().is_none()
                            && matches!(cst.height, SizeVal::Auto)
                        {
                            let (min_h, max_h) = flex_item_height_bounds(cst.as_ref(), avail_h);
                            Some(def_h.min(max_h).max(min_h))
                        } else {
                            None
                        }
                    }
                    _ => None,
                })
            } else {
                None
            };
            boxes.push(*layout_flex_item(
                doc, styles, st, &items[i], target_ws[k], None, initial_stretch_h, avail_h, cb, vp,
                link_href, link_node, ctx, depth,
            ));
        }

        let used: f32 = boxes
            .iter()
            .enumerate()
            .map(|(k, b)| {
                let (ml, mr, _, _) = item_margins[line_spec[k].0];
                b.rect.w + ml + mr
            })
            .sum();
        let mut free = (iw - used - line_gap_total).max(0.0);
        let auto_count: usize = line_spec
            .iter()
            .map(|&(i, _)| {
                let (_, _, auto_l, auto_r) = item_margins[i];
                usize::from(auto_l) + usize::from(auto_r)
            })
            .sum();
        let auto_margin = if auto_count > 0 && free > 0.0 {
            let share = free / auto_count as f32;
            free = 0.0;
            share
        } else {
            0.0
        };
        let (mut cx, extra_gap) = match st.justify {
            JustifyContent::Start => (ix, col_gap),
            JustifyContent::Center => (ix + free * 0.5, col_gap),
            JustifyContent::End => (ix + free, col_gap),
            JustifyContent::SpaceBetween if boxes.len() > 1 => (ix, col_gap + free / (boxes.len() - 1) as f32),
            JustifyContent::SpaceAround => {
                let eg = free / boxes.len() as f32;
                (ix + eg * 0.5, col_gap + eg)
            }
            _ => (ix, col_gap),
        };
        let row_h = boxes.iter().map(|b| b.rect.h).fold(0.0f32, f32::max).max(min_row_h);
        for (k, mut b) in boxes.into_iter().enumerate() {
            let item_idx = line_spec[k].0;
            let (ml, mr, auto_l, auto_r) = item_margins[item_idx];
            let res_ml = if auto_l { auto_margin } else { ml };
            let res_mr = if auto_r { auto_margin } else { mr };
            let align = b.style.align_self.unwrap_or(st.align);
            if align == AlignItems::Stretch
                && b.style.height_calc().is_none()
                && matches!(b.style.height, SizeVal::Auto)
            {
                let (min_h, max_h) = flex_item_height_bounds(&b.style, avail_h);
                let target_h = row_h.min(max_h).max(min_h);
                if b.rect.h < target_h - 0.01 {
                    let needs_relayout = matches!(items[item_idx], FlexItem::Elem(_, _))
                        && !b.children.is_empty()
                        && (b.style.display.is_flex() || b.style.display.is_grid()
                            || b.children.iter().any(|c| {
                                matches!(c.style.height, SizeVal::Pct(_))
                                    || c.style.height_calc().is_some_and(CalcExpr::has_pct)
                                    || matches!(c.style.position, Position::Absolute)
                            }));
                    if needs_relayout {
                        b = *layout_flex_item(
                            doc, styles, st, &items[item_idx], target_ws[k], None, Some(target_h), avail_h,
                            cb, vp, link_href, link_node, ctx, depth,
                        );
                    } else {
                        b.rect.h = target_h;
                    }
                    refresh_sticky_bounds_on_resize(&mut b);
                }
            }
            let dy = match align {
                AlignItems::Center => (row_h - b.rect.h) * 0.5,
                AlignItems::End => row_h - b.rect.h,
                _ => 0.0,
            };
            cx += res_ml;
            let dx = cx - b.rect.x;
            let dy_total = cy + dy - b.rect.y;
            shift_box(&mut b, dx, dy_total);
            cx += b.rect.w + res_mr + extra_gap;
            out.push(b);
        }
        cy += row_h;
    }
    (cy - iy).max(0.0)
}

#[allow(clippy::too_many_arguments)]
fn layout_grid(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    ix: f32,
    iy: f32,
    iw: f32,
    avail_h: Option<f32>,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    before_pseudo: Option<(&ComputedStyle, &str)>,
    after_pseudo: Option<(&ComputedStyle, &str)>,
    out: &mut Vec<LayoutBox>,
    deferred_abs: &mut Vec<NodeId>,
    depth: usize,
) -> f32 {
    enum GridItem<'s, 'p> {
        Elem(NodeId, ResolvedStyle<'s>),
        Pseudo(&'p ComputedStyle, &'p str),
    }
    impl<'s, 'p> GridItem<'s, 'p> {
        fn style(&self) -> &ComputedStyle {
            match self {
                GridItem::Elem(_, cst) => cst.as_ref(),
                GridItem::Pseudo(pst, _) => pst,
            }
        }
        fn eq_elem(&self, cid: NodeId) -> bool {
            matches!(*self, GridItem::Elem(x, _) if x == cid)
        }
    }

    let mut kids: Vec<GridItem<'_, '_>> = Vec::new();
    if let Some((pst, ptext)) = before_pseudo {
        kids.push(GridItem::Pseudo(pst, ptext));
    }
    for c in layout_children(doc, styles, id) {
        if !matches!(doc.nodes[c.0].kind, NodeKind::Element(_)) {
            continue;
        }
        let cst = resolve_child_style(doc, styles, c, st, ctx);
        if cst.display == Display::None {
            continue;
        }
        if matches!(cst.position, Position::Absolute | Position::Fixed) {
            deferred_abs.push(c);
            continue;
        }
        kids.push(GridItem::Elem(c, cst));
    }
    if let Some((pst, ptext)) = after_pseudo {
        kids.push(GridItem::Pseudo(pst, ptext));
    }
    if kids.is_empty() {
        return 0.0;
    }

    let area_cols = st
        .grid_template_areas()
        .iter()
        .map(|(_, _, ce, _, _)| ce.saturating_sub(1))
        .max()
        .unwrap_or(0)
        .min(512);
    let area_rows = st
        .grid_template_areas()
        .iter()
        .map(|(_, _, _, _, re)| re.saturating_sub(1))
        .max()
        .unwrap_or(0)
        .min(512);

    let expanded = expand_grid_tracks(st.grid_template_cols(), iw, st.col_gap);
    let mut col_tracks: Vec<GridTrack> = expanded.iter().map(|(t, _)| t.clone()).collect();
    let mut auto_fit_flags: Vec<bool> = expanded.iter().map(|(_, af)| *af).collect();
    while col_tracks.len() < area_cols {
        col_tracks.push(GridTrack::Auto);
        auto_fit_flags.push(false);
    }
    let num_cols = col_tracks.len().max(1);

    let mut placed: Vec<(usize, usize, usize, usize, usize)> = Vec::with_capacity(kids.len());
    let mut occ: Vec<Vec<bool>> = Vec::new();
    let mut stretch_cols: Vec<(usize, usize, usize)> = Vec::new();
    let mut neg_row_placed: Vec<usize> = Vec::new();
    let explicit_rows = st.grid_template_rows().len().max(area_rows);
    let max_rows = kids.len().saturating_mul(2).max(explicit_rows).max(256).min(4096);
    let ensure_rows = |occ: &mut Vec<Vec<bool>>, stretches: &[(usize, usize, usize)], rows: usize| {
        let target = rows.min(max_rows);
        while occ.len() < target {
            let row_idx = occ.len();
            let mut row = vec![false; num_cols];
            for &(r0, c0, cws) in stretches {
                if row_idx >= r0 {
                    for cell in row.iter_mut().skip(c0).take(cws) {
                        *cell = true;
                    }
                }
            }
            occ.push(row);
        }
    };
    let has_neg_row = |p: &GridPlacement| {
        matches!(p.start, GridLine::Line(n) if n < 0)
            || matches!(p.end, GridLine::Line(n) if n < 0)
    };
    let resolve_neg_row_start = |p: &GridPlacement| -> Option<usize> {
        match &p.start {
            GridLine::Line(n) if *n > 0 => Some((*n - 1) as usize),
            GridLine::Named(name, cnt) => resolve_named_grid_line(
                name,
                *cnt,
                false,
                st.grid_row_line_names(),
                st.grid_template_areas(),
                false,
            ),
            _ => None,
        }
    };

    for (ki, item) in kids.iter().enumerate() {
        let cst = item.style();
        let (cs, cspan) = resolve_grid_placement(
            cst.grid_col().unwrap_or(&DEFAULT_GRID_PLACEMENT),
            st.grid_col_line_names(),
            st.grid_template_areas(),
            true,
            num_cols,
            true,
        );
        let neg_r = has_neg_row(cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT));
        let (rs, raw_rspan) = if neg_r {
            (resolve_neg_row_start(cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT)), 1)
        } else {
            resolve_grid_placement(
                cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT),
                st.grid_row_line_names(),
                st.grid_template_areas(),
                false,
                explicit_rows.max(64),
                false,
            )
        };
        if let (Some(c0), Some(raw_r0)) = (cs, rs) {
            let col0 = c0.min(num_cols - 1);
            let cw_span = cspan.min(num_cols - col0);
            let r0 = raw_r0.min(max_rows.saturating_sub(1));
            let rspan = raw_rspan.min(max_rows.saturating_sub(r0)).max(1);
            ensure_rows(&mut occ, &stretch_cols, r0.saturating_add(rspan).min(max_rows));
            for row in occ.iter_mut().skip(r0).take(rspan) {
                for cell in row.iter_mut().skip(col0).take(cw_span) {
                    *cell = true;
                }
            }
            let p_idx = placed.len();
            placed.push((ki, r0, col0, rspan, cw_span));
            if neg_r {
                neg_row_placed.push(p_idx);
                if cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT).end == GridLine::Line(-1) {
                    stretch_cols.push((r0, col0, cw_span));
                    for row in occ.iter_mut().skip(r0) {
                        for cell in row.iter_mut().skip(col0).take(cw_span) {
                            *cell = true;
                        }
                    }
                }
            }
        }
    }

    let mut cur_r = 0usize;
    let mut cur_c = 0usize;
    for (ki, item) in kids.iter().enumerate() {
        if let GridItem::Elem(cid, _) = item {
            if placed.iter().any(|p| kids[p.0].eq_elem(*cid)) {
                continue;
            }
        } else if placed.iter().any(|p| p.0 == ki) {
            continue;
        }
        let cst = item.style();
        let (cs, cspan) = resolve_grid_placement(
            cst.grid_col().unwrap_or(&DEFAULT_GRID_PLACEMENT),
            st.grid_col_line_names(),
            st.grid_template_areas(),
            true,
            num_cols,
            true,
        );
        let neg_r = has_neg_row(cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT));
        let (rs, raw_rspan) = if neg_r {
            (resolve_neg_row_start(cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT)), 1)
        } else {
            resolve_grid_placement(
                cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT),
                st.grid_row_line_names(),
                st.grid_template_areas(),
                false,
                explicit_rows.max(64),
                false,
            )
        };
        let rs = rs.map(|r0| r0.min(max_rows.saturating_sub(1)));
        let rspan = raw_rspan.min(max_rows).max(1);
        let cw_span = cspan.min(num_cols);
        let (placed_r, placed_c) = if let Some(c0) = cs {
            let col0 = c0.min(num_cols - 1);
            let cws = cw_span.min(num_cols - col0);
            let mut r = rs.unwrap_or(0);
            loop {
                if r >= max_rows {
                    break (max_rows.saturating_sub(1), col0);
                }
                ensure_rows(&mut occ, &stretch_cols, r.saturating_add(rspan).min(max_rows));
                let span_end = r.saturating_add(rspan).min(occ.len());
                let free = (r..span_end).all(|rr| (col0..col0 + cws).all(|cc| !occ[rr][cc]));
                if free {
                    break (r, col0);
                }
                r += 1;
            }
        } else {
            let mut r = rs.unwrap_or(cur_r);
            let mut c = if rs.is_some() { 0 } else { cur_c };
            loop {
                if r >= max_rows {
                    break (max_rows.saturating_sub(1), 0);
                }
                if c + cw_span > num_cols {
                    r += 1;
                    c = 0;
                    continue;
                }
                ensure_rows(&mut occ, &stretch_cols, r.saturating_add(rspan).min(max_rows));
                let span_end = r.saturating_add(rspan).min(occ.len());
                let free = (r..span_end).all(|rr| (c..c + cw_span).all(|cc| !occ[rr][cc]));
                if free {
                    cur_r = r;
                    cur_c = c + cw_span;
                    break (r, c);
                }
                c += 1;
            }
        };
        let placed_r = placed_r.min(max_rows.saturating_sub(1));
        let final_rspan = rspan.min(max_rows.saturating_sub(placed_r)).max(1);
        let cws = cw_span.min(num_cols - placed_c);
        ensure_rows(&mut occ, &stretch_cols, placed_r.saturating_add(final_rspan).min(max_rows));
        for row in occ.iter_mut().skip(placed_r).take(final_rspan) {
            for cell in row.iter_mut().skip(placed_c).take(cws) {
                *cell = true;
            }
        }
        let p_idx = placed.len();
        placed.push((ki, placed_r, placed_c, final_rspan, cws));
        if neg_r {
            neg_row_placed.push(p_idx);
            if cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT).end == GridLine::Line(-1) {
                stretch_cols.push((placed_r, placed_c, cws));
                for row in occ.iter_mut().skip(placed_r) {
                    for cell in row.iter_mut().skip(placed_c).take(cws) {
                        *cell = true;
                    }
                }
            }
        }
    }

    if !neg_row_placed.is_empty() {
        let placed_rows = occ.len();
        let row_limit = explicit_rows.max(placed_rows).max(1).min(max_rows);
        for p_idx in neg_row_placed {
            let (ki, cur_r0, c0, _, cws) = placed[p_idx];
            let cst = kids[ki].style();
            let (rs, rspan) = resolve_grid_placement(
                cst.grid_row().unwrap_or(&DEFAULT_GRID_PLACEMENT),
                st.grid_row_line_names(),
                st.grid_template_areas(),
                false,
                row_limit,
                true,
            );
            let r0 = rs.unwrap_or(cur_r0).min(row_limit.saturating_sub(1));
            let clamped_rspan = rspan.min(row_limit.saturating_sub(r0)).max(1);
            ensure_rows(&mut occ, &[], r0.saturating_add(clamped_rspan).min(max_rows));
            for row in occ.iter_mut().skip(r0).take(clamped_rspan) {
                for cell in row.iter_mut().skip(c0).take(cws) {
                    *cell = true;
                }
            }
            placed[p_idx].1 = r0;
            placed[p_idx].3 = clamped_rspan;
        }
    }

    let mut collapsed = vec![false; num_cols];
    for (c, flag) in collapsed.iter_mut().enumerate() {
        let is_af = auto_fit_flags.get(c).copied().unwrap_or(false);
        if is_af && !occ.iter().any(|row| row.get(c).copied().unwrap_or(false)) {
            *flag = true;
        }
    }
    let has_fr = (0..num_cols).any(|c| {
        !collapsed[c]
            && track_has_fr(col_tracks.get(c).unwrap_or(&GridTrack::Fr(1.0)))
    });
    let mut intrinsic_col_w = vec![(0.0f32, 0.0f32); num_cols];
    let any_intrinsic_col = (0..num_cols).any(|c| {
        !collapsed[c]
            && track_uses_intrinsic(col_tracks.get(c).unwrap_or(&GridTrack::Fr(1.0)), has_fr)
    });
    if any_intrinsic_col {
        for &(ki, _r0, c0, _rspan, cspan) in &placed {
            if cspan != 1 || collapsed[c0] {
                continue;
            }
            if !track_uses_intrinsic(col_tracks.get(c0).unwrap_or(&GridTrack::Fr(1.0)), has_fr) {
                continue;
            }
            let item = &kids[ki];
            let cst = item.style();
            let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left.max(0.0) })
                + (if cst.margin_auto_right { 0.0 } else { cst.margin.right.max(0.0) });
            let (iw_min, iw_max) = match item {
                GridItem::Elem(cid, cst_cow) => {
                    let cpad = resolve_padding_edges(cst, iw);
                    let cpb = cpad.left
                        + cpad.right
                        + cst.border_width.left
                        + cst.border_width.right;
                    let explicit_px = if let Some(expr) = cst.width_calc().filter(|e| !e.has_pct()) {
                        let px = expr.eval(iw);
                        Some(if cst.box_sizing_border { px.max(cpb) } else { px + cpb })
                    } else if let SizeVal::Px(px) = cst.width {
                        Some(if cst.box_sizing_border { px.max(cpb) } else { px + cpb })
                    } else {
                        None
                    };
                    if let Some(ew) = explicit_px {
                        let w = clamp_box_width(ew, iw, cst);
                        (w, w)
                    } else {
                        let max_raw =
                            intrinsic_width_inner(doc, styles, *cid, cst_cow.owned_override(), ctx, iw, 0).0;
                        let min_raw =
                            min_content_width(doc, styles, *cid, cst_cow.owned_override(), ctx, iw, 0)
                                .min(max_raw);
                        (clamp_box_width(min_raw, iw, cst), clamp_box_width(max_raw, iw, cst))
                    }
                }
                GridItem::Pseudo(pst, ptext) => {
                    let pw = pseudo_flex_width(pst, ptext, iw, ctx.metrics, None, true);
                    (pw, pw)
                }
            };
            intrinsic_col_w[c0].0 = intrinsic_col_w[c0].0.max(iw_min + mx);
            intrinsic_col_w[c0].1 = intrinsic_col_w[c0].1.max(iw_max + mx);
        }
    }
    let col_widths = resolve_track_sizes(&col_tracks, num_cols, iw, st.col_gap, &collapsed, &intrinsic_col_w);

    let num_rows = occ.len().max(explicit_rows).max(1);
    let mut row_heights = vec![0.0f32; num_rows];
    for (r, rh) in row_heights.iter_mut().enumerate() {
        let tr = st.grid_template_rows().get(r).or(st.grid_auto_rows());
        if let Some(t) = tr {
            *rh = match t {
                GridTrack::Px(px) => *px,
                GridTrack::Pct(p) => avail_h.map_or(0.0, |h| h * p / 100.0),
                GridTrack::MinMax(lo, _) => track_min_px(lo, avail_h.unwrap_or(0.0)),
                GridTrack::Fr(_)
                | GridTrack::Auto
                | GridTrack::MinContent
                | GridTrack::MaxContent
                | GridTrack::AutoFill(_)
                | GridTrack::AutoFit(_) => 0.0,
            };
        }
    }

    let mut col_x = vec![ix; num_cols];
    let mut cx = ix;
    for (i, &w) in col_widths.iter().enumerate() {
        col_x[i] = cx;
        if !collapsed[i] {
            cx += w + st.col_gap;
        }
    }

    let mut item_boxes = Vec::with_capacity(placed.len());
    for (ki, r0, c0, rspan, cspan) in &placed {
        let item = &kids[*ki];
        let cst = item.style();
        let active_span = (*c0..*c0 + *cspan).filter(|&c| !collapsed[c]).count();
        let cell_w: f32 = col_widths[*c0..*c0 + *cspan].iter().sum::<f32>()
            + st.col_gap * active_span.saturating_sub(1) as f32;
        let j_align = cst.justify_self.unwrap_or(st.justify_items);
        let b = match item {
            GridItem::Elem(cid, cst_cow) => {
                let cst_pad = with_resolved_padding(cst, cell_w);
                let cst = cst_pad.as_ref();
                let child_ovr = if cst_pad.owned_override().is_some() {
                    cst_pad.owned_override()
                } else {
                    cst_cow.owned_override()
                };
                if j_align != AlignItems::Stretch
                    && cst.width_calc().is_none()
                    && matches!(cst.width, SizeVal::Auto)
                {
                    let mx = (if cst.margin_auto_left { 0.0 } else { cst.margin.left })
                        + (if cst.margin_auto_right { 0.0 } else { cst.margin.right });
                    let avail_item_w = (cell_w - mx).max(0.0);
                    let intr_w = intrinsic_width_inner(
                        doc,
                        styles,
                        *cid,
                        child_ovr,
                        ctx,
                        avail_item_w,
                        0,
                    )
                    .0;
                    let target_w = clamp_box_width(intr_w.min(avail_item_w), cell_w, cst);
                    let mut tmp = cst.clone();
                    tmp.width = SizeVal::Px(target_w);
                    if let Some(r) = tmp.rare.as_deref_mut() { r.width_calc = None; }
                    tmp.min_width = SizeVal::Auto;
                    if let Some(r) = tmp.rare.as_deref_mut() { r.min_width_calc = None; }
                    tmp.max_width = SizeVal::Auto;
                    if let Some(r) = tmp.rare.as_deref_mut() { r.max_width_calc = None; }
                    tmp.box_sizing_border = true;
                    let mut lb = *layout_block(
                        doc, styles, *cid, &tmp, 0.0, 0.0, cell_w, avail_h, cb, vp, link_href,
                        link_node, ctx, depth,
                    );
                    lb.style = Rc::new(cst.clone());
                    lb
                } else {
                    *layout_block(
                        doc, styles, *cid, cst, 0.0, 0.0, cell_w, avail_h, cb, vp, link_href,
                        link_node, ctx, depth,
                    )
                }
            }
            GridItem::Pseudo(pst, ptext) => {
                let pst_pad = with_resolved_padding(*pst, cell_w);
                let pst = pst_pad.as_ref();
                if j_align != AlignItems::Stretch
                    && pst.width_calc().is_none()
                    && matches!(pst.width, SizeVal::Auto)
                {
                    let mx = (if pst.margin_auto_left { 0.0 } else { pst.margin.left })
                        + (if pst.margin_auto_right { 0.0 } else { pst.margin.right });
                    let avail_item_w = (cell_w - mx).max(0.0);
                    let pad_x = pst.padding.left
                        + pst.padding.right
                        + pst.border_width.left
                        + pst.border_width.right;
                    let (tw, _) = ctx.metrics.measure(
                        ptext,
                        pst.font_size,
                        pst.font_weight,
                        pst.font_italic,
                        pst.font_mono,
                        &pst.font_family,
                    );
                    let target_w = clamp_box_width((tw + pad_x).min(avail_item_w), cell_w, pst);
                    let mut tmp = pst.clone();
                    tmp.width = SizeVal::Px(target_w);
                    if let Some(r) = tmp.rare.as_deref_mut() { r.width_calc = None; }
                    tmp.min_width = SizeVal::Auto;
                    if let Some(r) = tmp.rare.as_deref_mut() { r.min_width_calc = None; }
                    tmp.max_width = SizeVal::Auto;
                    if let Some(r) = tmp.rare.as_deref_mut() { r.max_width_calc = None; }
                    tmp.box_sizing_border = true;
                    let mut lb = build_pseudo_box(
                        id, &tmp, ptext, 0.0, 0.0, cell_w, avail_h, link_href, link_node,
                        ctx.metrics,
                    );
                    lb.style = Rc::new(pst.clone());
                    lb
                } else {
                    build_pseudo_box(
                        id, pst, ptext, 0.0, 0.0, cell_w, avail_h, link_href, link_node,
                        ctx.metrics,
                    )
                }
            }
        };
        if *rspan == 1 {
            row_heights[*r0] = row_heights[*r0].max(b.rect.h + cst.margin.top + cst.margin.bottom);
        }
        item_boxes.push((b, *r0, *c0, *rspan, *cspan, cell_w));
    }

    for (b, r0, _c0, rspan, _cspan, _cell_w) in &item_boxes {
        if *rspan <= 1 {
            continue;
        }
        let needed = b.rect.h + b.style.margin.top + b.style.margin.bottom;
        let cur_h: f32 = row_heights[*r0..*r0 + *rspan].iter().sum::<f32>()
            + st.row_gap * rspan.saturating_sub(1) as f32;
        if needed > cur_h {
            let deficit = needed - cur_h;
            let auto_rows: Vec<usize> = (*r0..*r0 + *rspan)
                .filter(|&r| {
                    !matches!(
                        st.grid_template_rows().get(r).or(st.grid_auto_rows()),
                        Some(GridTrack::Px(_) | GridTrack::Pct(_))
                    )
                })
                .collect();
            if !auto_rows.is_empty() {
                let share = deficit / auto_rows.len() as f32;
                for r in auto_rows {
                    row_heights[r] += share;
                }
            } else {
                row_heights[*r0 + *rspan - 1] += deficit;
            }
        }
    }

    let mut row_y = vec![iy; num_rows];
    let mut cy = iy;
    for (i, &h) in row_heights.iter().enumerate() {
        row_y[i] = cy;
        cy += h + st.row_gap;
    }
    let total_h = (cy - iy - st.row_gap).max(0.0);

    for (mut b, r0, c0, rspan, _cspan, cell_w) in item_boxes {
        let cell_h: f32 = row_heights[r0..r0 + rspan].iter().sum::<f32>()
            + st.row_gap * rspan.saturating_sub(1) as f32;
        let j_align = b.style.justify_self.unwrap_or(st.justify_items);
        let a_align = b.style.align_self.unwrap_or(st.align);
        let ml = if b.style.margin_auto_left { 0.0 } else { b.style.margin.left };
        let mr = if b.style.margin_auto_right { 0.0 } else { b.style.margin.right };
        let mut resized = false;
        if j_align == AlignItems::Stretch
            && b.style.width_calc().is_none()
            && matches!(b.style.width, SizeVal::Auto)
        {
            let target_w = (cell_w - ml - mr).max(0.0);
            if (b.rect.w - target_w).abs() > 1e-4 {
                b.rect.w = target_w;
                resized = true;
            }
        }
        let dx = match j_align {
            AlignItems::Center => ml + ((cell_w - ml - mr) - b.rect.w) * 0.5,
            AlignItems::End => cell_w - mr - b.rect.w,
            _ => ml,
        };
        let dy = match a_align {
            AlignItems::Center => (cell_h - b.rect.h) * 0.5,
            AlignItems::End => cell_h - b.rect.h,
            _ => 0.0,
        };
        if a_align == AlignItems::Stretch
            && b.style.height_calc().is_none()
            && matches!(b.style.height, SizeVal::Auto)
            && (b.rect.h - cell_h).abs() > 1e-4
        {
            b.rect.h = cell_h;
            resized = true;
        }
        let (bx, by) = (b.rect.x, b.rect.y);
        shift_box(&mut b, col_x[c0] + dx - bx, row_y[r0] + dy - by);
        if resized {
            refresh_sticky_bounds_on_resize(&mut b);
        }
        out.push(b);
    }
    total_h
}

fn grid_line_to_idx(n: i32, limit: usize) -> usize {
    let lim = limit.min(i64::MAX as usize) as i64;
    if n < 0 {
        lim.saturating_add(1).saturating_add(i64::from(n)).max(0) as usize
    } else {
        i64::from(n).saturating_sub(1).max(0) as usize
    }
}

fn collect_matching_grid_lines(
    name: &str,
    line_names: &[(String, usize)],
    areas: &[(String, usize, usize, usize, usize)],
    is_col: bool,
) -> Vec<usize> {
    let mut out = Vec::new();
    for (ln, line) in line_names {
        if ln.as_str() == name {
            out.push(*line);
        }
    }
    if !areas.is_empty() {
        if let Some(base) = name.strip_suffix("-start") {
            for (aname, cs, _, rs, _) in areas {
                if aname.as_str() == base {
                    out.push(if is_col { *cs } else { *rs });
                }
            }
        } else if let Some(base) = name.strip_suffix("-end") {
            for (aname, _, ce, _, re) in areas {
                if aname.as_str() == base {
                    out.push(if is_col { *ce } else { *re });
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn find_first_suffixed_grid_line(
    base: &str,
    is_end: bool,
    line_names: &[(String, usize)],
    areas: &[(String, usize, usize, usize, usize)],
    is_col: bool,
) -> Option<usize> {
    let suffix = if is_end { "-end" } else { "-start" };
    let mut best: Option<usize> = None;
    for (ln, line) in line_names {
        if ln.strip_suffix(suffix) == Some(base) {
            best = Some(best.map_or(*line, |b| b.min(*line)));
        }
    }
    for (aname, cs, ce, rs, re) in areas {
        if aname.as_str() == base {
            let line = if is_col {
                if is_end { *ce } else { *cs }
            } else if is_end {
                *re
            } else {
                *rs
            };
            best = Some(best.map_or(line, |b| b.min(line)));
        }
    }
    best.map(|l| l.saturating_sub(1))
}

fn resolve_named_grid_line(
    name: &str,
    count: Option<i32>,
    is_end: bool,
    line_names: &[(String, usize)],
    areas: &[(String, usize, usize, usize, usize)],
    is_col: bool,
) -> Option<usize> {
    if line_names.is_empty() && areas.is_empty() {
        return None;
    }
    if let Some(n) = count {
        if n == 0 {
            return None;
        }
        let lines = collect_matching_grid_lines(name, line_names, areas, is_col);
        if lines.is_empty() {
            return None;
        }
        if n > 0 {
            let idx = (n as usize).saturating_sub(1);
            return lines.get(idx).map(|&l| l.saturating_sub(1));
        }
        let from_end = i64::from(n).unsigned_abs() as usize;
        return (from_end <= lines.len()).then(|| lines[lines.len() - from_end].saturating_sub(1));
    }
    if let Some(idx) = find_first_suffixed_grid_line(name, is_end, line_names, areas, is_col) {
        return Some(idx);
    }
    let lines = collect_matching_grid_lines(name, line_names, areas, is_col);
    lines.first().map(|&l| l.saturating_sub(1))
}

fn resolve_grid_placement(
    p: &GridPlacement,
    line_names: &[(String, usize)],
    areas: &[(String, usize, usize, usize, usize)],
    is_col: bool,
    limit: usize,
    clamp_span: bool,
) -> (Option<usize>, usize) {
    let mut s = match &p.start {
        GridLine::Line(n) => Some(grid_line_to_idx(*n, limit)),
        GridLine::Named(name, cnt) => {
            resolve_named_grid_line(name, *cnt, false, line_names, areas, is_col)
        }
        GridLine::Auto | GridLine::Span(_, _) => None,
    };
    let e = match &p.end {
        GridLine::Line(n) => Some(grid_line_to_idx(*n, limit)),
        GridLine::Named(name, cnt) => {
            resolve_named_grid_line(name, *cnt, true, line_names, areas, is_col)
        }
        GridLine::Auto | GridLine::Span(_, _) => None,
    };

    let span = match (&p.start, &p.end) {
        (GridLine::Span(n, _), GridLine::Span(_, _)) => (*n).max(1) as usize,
        (_, GridLine::Span(n, Some(name))) => {
            let count = (*n).max(1) as usize;
            if let Some(st_i) = s {
                let s_line = st_i + 1;
                let lines = collect_matching_grid_lines(name, line_names, areas, is_col);
                lines
                    .into_iter()
                    .filter(|&l| l > s_line)
                    .nth(count - 1)
                    .map_or(count, |e_line| e_line.saturating_sub(s_line).max(1))
            } else {
                count
            }
        }
        (_, GridLine::Span(n, None)) => (*n).max(1) as usize,
        (GridLine::Span(n, Some(name)), _) => {
            let count = (*n).max(1) as usize;
            if let Some(e_i) = e {
                let e_line = e_i + 1;
                let lines = collect_matching_grid_lines(name, line_names, areas, is_col);
                if let Some(s_line) = lines.into_iter().filter(|&l| l < e_line).rev().nth(count - 1) {
                    s = Some(s_line.saturating_sub(1));
                    e_line.saturating_sub(s_line).max(1)
                } else {
                    s = Some(e_i.saturating_sub(count));
                    count
                }
            } else {
                count
            }
        }
        (GridLine::Span(n, None), _) => {
            let count = (*n).max(1) as usize;
            if let Some(e_i) = e {
                s = Some(e_i.saturating_sub(count));
            }
            count
        }
        _ => match (s, e) {
            (Some(st_i), Some(e_i)) => {
                if e_i < st_i {
                    s = Some(e_i);
                    st_i - e_i
                } else {
                    (e_i - st_i).max(1)
                }
            }
            (None, Some(e_i)) => {
                s = Some(e_i.saturating_sub(1));
                1
            }
            _ => 1,
        },
    };

    let final_span = if clamp_span {
        span.min(limit.max(1))
    } else {
        span.max(1)
    };
    (s, final_span)
}

fn expand_grid_tracks(tracks: &[GridTrack], avail: f32, gap: f32) -> Vec<(GridTrack, bool)> {
    if tracks.is_empty() {
        return vec![(GridTrack::Fr(1.0), false)];
    }
    let mut fixed_non_auto = 0.0f32;
    let mut non_auto_count = 0usize;
    let mut auto_repeat_count = 0usize;
    for t in tracks {
        match t {
            GridTrack::AutoFill(_) | GridTrack::AutoFit(_) => auto_repeat_count += 1,
            other => {
                non_auto_count += 1;
                fixed_non_auto += track_min_px(other, avail);
            }
        }
    }
    let rem_avail = if auto_repeat_count > 0 && non_auto_count > 0 {
        let fixed_gaps = gap * non_auto_count as f32;
        (avail - fixed_non_auto - fixed_gaps).max(0.0) / auto_repeat_count as f32
    } else {
        avail
    };
    let mut out = Vec::new();
    for t in tracks {
        match t {
            GridTrack::AutoFill(inner) => {
                let raw = track_min_px(inner, rem_avail);
                let min_w = if raw > 0.0 { raw.max(1.0) } else { 40.0 };
                let count = ((rem_avail + gap) / (min_w + gap)).floor().max(1.0) as usize;
                for _ in 0..count.min(64) {
                    out.push(((**inner).clone(), false));
                }
            }
            GridTrack::AutoFit(inner) => {
                let raw = track_min_px(inner, rem_avail);
                let min_w = if raw > 0.0 { raw.max(1.0) } else { 40.0 };
                let count = ((rem_avail + gap) / (min_w + gap)).floor().max(1.0) as usize;
                for _ in 0..count.min(64) {
                    out.push(((**inner).clone(), true));
                }
            }
            other => out.push((other.clone(), false)),
        }
    }
    out
}

fn track_min_px(t: &GridTrack, avail: f32) -> f32 {
    match t {
        GridTrack::Px(px) => *px,
        GridTrack::Pct(p) => avail * p / 100.0,
        GridTrack::MinMax(lo, _) => track_min_px(lo, avail),
        GridTrack::Fr(_)
        | GridTrack::Auto
        | GridTrack::MinContent
        | GridTrack::MaxContent
        | GridTrack::AutoFill(_)
        | GridTrack::AutoFit(_) => 0.0,
    }
}

fn track_has_fr(t: &GridTrack) -> bool {
    matches!(t, GridTrack::Fr(_))
        || matches!(t, GridTrack::MinMax(_, hi) if matches!(hi.as_ref(), GridTrack::Fr(_)))
}

fn track_uses_intrinsic(t: &GridTrack, has_fr: bool) -> bool {
    match t {
        GridTrack::MinContent | GridTrack::MaxContent => true,
        GridTrack::Auto => has_fr,
        GridTrack::MinMax(lo, hi) => {
            matches!(lo.as_ref(), GridTrack::MinContent | GridTrack::MaxContent)
                || (matches!(lo.as_ref(), GridTrack::Auto) && has_fr)
                || matches!(hi.as_ref(), GridTrack::MinContent | GridTrack::MaxContent)
                || (matches!(hi.as_ref(), GridTrack::Auto) && has_fr)
        }
        GridTrack::Px(_)
        | GridTrack::Pct(_)
        | GridTrack::Fr(_)
        | GridTrack::AutoFill(_)
        | GridTrack::AutoFit(_) => false,
    }
}

fn resolve_track_sizes(
    tracks: &[GridTrack],
    count: usize,
    avail: f32,
    gap: f32,
    collapsed: &[bool],
    intrinsic_col_w: &[(f32, f32)],
) -> Vec<f32> {
    let active_count = (0..count).filter(|&i| !collapsed.get(i).copied().unwrap_or(false)).count();
    let gaps = gap * active_count.saturating_sub(1) as f32;
    let usable = (avail - gaps).max(0.0);
    let has_fr = (0..count).any(|i| {
        !collapsed.get(i).copied().unwrap_or(false)
            && track_has_fr(tracks.get(i).unwrap_or(&GridTrack::Fr(1.0)))
    });

    let mut sizes = vec![0.0f32; count];
    let mut min_sz = vec![0.0f32; count];
    let mut max_px: Vec<Option<f32>> = vec![None; count];
    let mut fr_w = vec![0.0f32; count];
    let mut frozen = vec![false; count];
    let mut fixed_used = 0.0f32;

    for i in 0..count {
        if collapsed.get(i).copied().unwrap_or(false) {
            frozen[i] = true;
            continue;
        }
        let t = tracks.get(i).unwrap_or(&GridTrack::Fr(1.0));
        match t {
            GridTrack::Px(px) => {
                sizes[i] = *px;
                fixed_used += sizes[i];
                frozen[i] = true;
            }
            GridTrack::Pct(p) => {
                sizes[i] = usable * p / 100.0;
                fixed_used += sizes[i];
                frozen[i] = true;
            }
            _ => {}
        }
    }

    for i in 0..count {
        if frozen[i] {
            continue;
        }
        let t = tracks.get(i).unwrap_or(&GridTrack::Fr(1.0));
        let (intr_min, intr_max) = intrinsic_col_w.get(i).copied().unwrap_or((0.0, 0.0));
        match t {
            GridTrack::MinContent => {
                let rem = (usable - fixed_used).max(0.0);
                sizes[i] = intr_min.min(rem);
                fixed_used += sizes[i];
                frozen[i] = true;
            }
            GridTrack::MaxContent => {
                let rem = (usable - fixed_used).max(0.0);
                sizes[i] = intr_max.min(rem);
                fixed_used += sizes[i];
                frozen[i] = true;
            }
            GridTrack::Auto if has_fr => {
                let rem = (usable - fixed_used).max(0.0);
                sizes[i] = intr_max.min(rem);
                fixed_used += sizes[i];
                frozen[i] = true;
            }
            GridTrack::Fr(f) => fr_w[i] = (*f).max(0.0),
            GridTrack::Auto => fr_w[i] = 1.0,
            GridTrack::MinMax(lo, hi) => {
                let lo_px = match lo.as_ref() {
                    GridTrack::MinContent => intr_min.min(usable),
                    GridTrack::MaxContent => intr_max.min(usable),
                    GridTrack::Auto => {
                        if has_fr {
                            intr_min.min(usable)
                        } else {
                            0.0
                        }
                    }
                    other => track_min_px(other, usable),
                };
                min_sz[i] = lo_px;
                sizes[i] = lo_px;
                match hi.as_ref() {
                    GridTrack::Fr(f) => fr_w[i] = (*f).max(0.0),
                    GridTrack::Px(px) => max_px[i] = Some((*px).max(lo_px)),
                    GridTrack::Pct(p) => max_px[i] = Some((usable * p / 100.0).max(lo_px)),
                    GridTrack::MinContent => max_px[i] = Some(intr_min.min(usable).max(lo_px)),
                    GridTrack::MaxContent => max_px[i] = Some(intr_max.min(usable).max(lo_px)),
                    GridTrack::Auto => {
                        if has_fr {
                            max_px[i] = Some(intr_max.min(usable).max(lo_px));
                        } else {
                            fr_w[i] = 1.0;
                        }
                    }
                    GridTrack::MinMax(_, _) | GridTrack::AutoFill(_) | GridTrack::AutoFit(_) => {
                        fr_w[i] = 1.0;
                    }
                }
            }
            GridTrack::Px(_) | GridTrack::Pct(_) => {}
            GridTrack::AutoFill(_) | GridTrack::AutoFit(_) => fr_w[i] = 1.0,
        }
    }

    // Maximize non-flex bounded tracks (e.g. minmax(0, 768px)) before expanding fr tracks.
    let mut bounded_active: Vec<usize> = (0..count)
        .filter(|&i| !frozen[i] && max_px[i].is_some())
        .collect();
    if !bounded_active.is_empty() {
        let mut free = (usable - sizes.iter().sum::<f32>()).max(0.0);
        while free > 1e-4 && !bounded_active.is_empty() {
            let share = free / bounded_active.len() as f32;
            let mut next_active = Vec::new();
            let mut clamped_any = false;
            for &i in &bounded_active {
                let cap = max_px[i].unwrap_or(sizes[i]);
                let room = (cap - sizes[i]).max(0.0);
                if share >= room {
                    sizes[i] = cap;
                    free = (free - room).max(0.0);
                    frozen[i] = true;
                    clamped_any = true;
                } else {
                    next_active.push(i);
                }
            }
            if !clamped_any {
                for &i in &next_active {
                    sizes[i] += share;
                    frozen[i] = true;
                }
                bounded_active.clear();
                break;
            }
            bounded_active = next_active;
        }
        for i in bounded_active {
            frozen[i] = true;
        }
    }

    for _ in 0..count.max(1) {
        let fixed: f32 = (0..count).filter(|&i| frozen[i]).map(|i| sizes[i]).sum();
        let fr_sum: f32 = (0..count).filter(|&i| !frozen[i]).map(|i| fr_w[i]).sum();
        if fr_sum <= 0.0 {
            break;
        }
        let remain = (usable - fixed).max(0.0);
        let mut clamped_any = false;
        for i in 0..count {
            if frozen[i] {
                continue;
            }
            let share = remain * fr_w[i] / fr_sum;
            if share < min_sz[i] {
                sizes[i] = min_sz[i];
                frozen[i] = true;
                clamped_any = true;
            }
        }
        if !clamped_any {
            for i in 0..count {
                if !frozen[i] {
                    sizes[i] = remain * fr_w[i] / fr_sum;
                }
            }
            break;
        }
    }
    sizes
}

#[allow(clippy::too_many_arguments)]
fn layout_table(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    table: NodeId,
    table_st: &ComputedStyle,
    ix: f32,
    iy: f32,
    iw: f32,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    out: &mut Vec<LayoutBox>,
    depth: usize,
) -> (f32, f32) {
    let mut tr_ids = Vec::new();
    for child in layout_children(doc, styles, table) {
        let Some(e) = doc.elem(child) else { continue };
        match e.tag.as_str() {
            "tr" => tr_ids.push(child),
            "thead" | "tbody" | "tfoot" => {
                for sub in layout_children(doc, styles, child) {
                    if doc.elem(sub).is_some_and(|se| se.tag == "tr") {
                        tr_ids.push(sub);
                    }
                }
            }
            _ => {}
        }
    }
    let mut rows: Vec<(NodeId, ResolvedStyle<'_>, Vec<(NodeId, ResolvedStyle<'_>)>)> =
        Vec::new();
    for id in tr_ids {
        let tr_st = resolve_child_style(doc, styles, id, table_st, ctx);
        if tr_st.display == Display::None {
            continue;
        }
        let mut cells = Vec::new();
        for c in layout_children(doc, styles, id) {
            if !doc.elem(c).is_some_and(|e| matches!(e.tag.as_str(), "td" | "th")) {
                continue;
            }
            let cst = resolve_child_style(doc, styles, c, tr_st.as_ref(), ctx);
            if cst.display != Display::None {
                cells.push((c, cst));
            }
        }
        if !cells.is_empty() {
            rows.push((id, tr_st, cells));
        }
    }
    if rows.is_empty() {
        return (0.0, 0.0);
    }

    let parse_span = |cid: NodeId, attr: &str| -> usize {
        doc.elem(cid)
            .and_then(|e| e.get_attr(attr))
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(1)
            .clamp(1, 64)
    };

    let actual_rows = rows.len();
    let mut occ: Vec<Vec<bool>> = Vec::new();
    let mut placed: Vec<(usize, usize, usize, usize, usize, usize)> = Vec::new();
    let mut num_cols = 1usize;

    for (r, (_tr_id, _tr_st, cells)) in rows.iter().enumerate() {
        let mut c = 0usize;
        for (ci, (cid, _)) in cells.iter().enumerate() {
            let cid = *cid;
            while occ.get(r).and_then(|row| row.get(c)).copied().unwrap_or(false) {
                c += 1;
            }
            let cspan = parse_span(cid, "colspan");
            let rspan = parse_span(cid, "rowspan").min(actual_rows - r).max(1);
            num_cols = num_cols.max(c + cspan);
            if occ.len() < r + rspan {
                occ.resize_with(r + rspan, Vec::new);
            }
            for row in occ.iter_mut().skip(r).take(rspan) {
                if row.len() < c + cspan {
                    row.resize(c + cspan, false);
                }
                for slot in row.iter_mut().skip(c).take(cspan) {
                    *slot = true;
                }
            }
            placed.push((r, ci, r, c, rspan, cspan));
            c += cspan;
        }
    }

    let collapsed = table_st.border_collapse;
    let sp_x = if collapsed { 0.0 } else { table_st.border_spacing_x.max(0.0) };
    let sp_y = if collapsed { 0.0 } else { table_st.border_spacing_y.max(0.0) };

    let eff_cells: Option<Vec<ComputedStyle>> = if collapsed {
        let mut cell_grid: Vec<Vec<Option<usize>>> = vec![vec![None; num_cols]; actual_rows];
        let mut eff: Vec<ComputedStyle> = Vec::with_capacity(placed.len());
        let side_color = |st: &ComputedStyle, side: usize| -> Color {
            if st.border_colors[side].is_visible() {
                st.border_colors[side]
            } else {
                st.border_color
            }
        };
        for (idx, &(r_idx, ci, r, c, rspan, cspan)) in placed.iter().enumerate() {
            let mut st = rows[r_idx].2[ci].1.as_ref().clone();
            let tr_top = rows[r].1.as_ref();
            let tr_bot = rows[r + rspan - 1].1.as_ref();
            if tr_top.border_width.top > st.border_width.top {
                st.border_width.top = tr_top.border_width.top;
                st.border_colors[0] = side_color(tr_top, 0);
            }
            if tr_bot.border_width.bottom > st.border_width.bottom {
                st.border_width.bottom = tr_bot.border_width.bottom;
                st.border_colors[2] = side_color(tr_bot, 2);
            }
            if c == 0 && tr_top.border_width.left > st.border_width.left {
                st.border_width.left = tr_top.border_width.left;
                st.border_colors[3] = side_color(tr_top, 3);
            }
            if c + cspan == num_cols && tr_top.border_width.right > st.border_width.right {
                st.border_width.right = tr_top.border_width.right;
                st.border_colors[1] = side_color(tr_top, 1);
            }
            eff.push(st);
            for row in cell_grid.iter_mut().skip(r).take(rspan) {
                for slot in row.iter_mut().skip(c).take(cspan) {
                    *slot = Some(idx);
                }
            }
        }
        let orig_bw: Vec<Edges> = eff.iter().map(|s| s.border_width).collect();
        let mut suppress = vec![[false; 4]; placed.len()];
        for row in &cell_grid {
            for c in 0..num_cols.saturating_sub(1) {
                if let (Some(li), Some(ri)) = (row[c], row[c + 1]) {
                    if li != ri {
                        let lw = orig_bw[li].right;
                        let rw = orig_bw[ri].left;
                        if lw > 0.0 && rw > 0.0 {
                            if lw >= rw {
                                suppress[ri][3] = true;
                            } else {
                                suppress[li][1] = true;
                            }
                        }
                    }
                }
            }
        }
        for r in 0..actual_rows.saturating_sub(1) {
            for c in 0..num_cols {
                if let (Some(ti), Some(bi)) = (cell_grid[r][c], cell_grid[r + 1][c]) {
                    if ti != bi {
                        let tw = orig_bw[ti].bottom;
                        let bw = orig_bw[bi].top;
                        if tw > 0.0 && bw > 0.0 {
                            if tw >= bw {
                                suppress[bi][0] = true;
                            } else {
                                suppress[ti][2] = true;
                            }
                        }
                    }
                }
            }
        }
        for (idx, &(_r_idx, _ci, r, c, rspan, cspan)) in placed.iter().enumerate() {
            if r == 0 && table_st.border_width.top > 0.0 && table_st.border_width.top >= orig_bw[idx].top {
                suppress[idx][0] = true;
            }
            if c + cspan == num_cols
                && table_st.border_width.right > 0.0
                && table_st.border_width.right >= orig_bw[idx].right
            {
                suppress[idx][1] = true;
            }
            if r + rspan == actual_rows
                && table_st.border_width.bottom > 0.0
                && table_st.border_width.bottom >= orig_bw[idx].bottom
            {
                suppress[idx][2] = true;
            }
            if c == 0 && table_st.border_width.left > 0.0 && table_st.border_width.left >= orig_bw[idx].left {
                suppress[idx][3] = true;
            }
        }
        for (idx, st) in eff.iter_mut().enumerate() {
            if suppress[idx][0] {
                st.border_width.top = 0.0;
            }
            if suppress[idx][1] {
                st.border_width.right = 0.0;
            }
            if suppress[idx][2] {
                st.border_width.bottom = 0.0;
            }
            if suppress[idx][3] {
                st.border_width.left = 0.0;
            }
        }
        Some(eff)
    } else {
        None
    };

    let cell_explicit_w = |cid: NodeId, cst: &ComputedStyle| -> Option<f32> {
        let pad_b = cst.padding.left + cst.padding.right + cst.border_width.left + cst.border_width.right;
        if let Some(expr) = cst.width_calc() {
            let px = expr.eval(iw);
            if px > 0.0 {
                return Some(if cst.box_sizing_border || expr.has_pct() { px } else { px + pad_b });
            }
        }
        match cst.width {
            SizeVal::Px(px) if px > 0.0 => Some(px),
            SizeVal::Pct(p) if p > 0.0 => Some(iw * p / 100.0),
            _ => doc
                .elem(cid)
                .and_then(|e| e.get_attr("width"))
                .and_then(|w| parse_svg_attr_len(w, Some(iw), cst.font_size))
                .filter(|&w| w > 0.0),
        }
    };

    let measure_avail = iw.max(1.0);
    let mut explicit_w: Vec<Option<f32>> = vec![None; num_cols];
    let mut col_min = vec![0.0f32; num_cols];
    let mut col_max = vec![0.0f32; num_cols];

    for (idx, &(r_idx, ci, _r, c, _rspan, cspan)) in placed.iter().enumerate() {
        if cspan != 1 {
            continue;
        }
        let (cid, ref cst_cow) = rows[r_idx].2[ci];
        let (cst, ovr) = match eff_cells.as_ref() {
            Some(ec) => (&ec[idx], Some(&ec[idx])),
            None => (cst_cow.as_ref(), cst_cow.owned_override()),
        };
        if let Some(w) = cell_explicit_w(cid, cst) {
            explicit_w[c] = Some(explicit_w[c].map_or(w, |prev| prev.max(w)));
        }
        let c_max =
            intrinsic_width_inner(doc, styles, cid, ovr, ctx, measure_avail, 0).0;
        let c_min =
            min_content_width(doc, styles, cid, ovr, ctx, measure_avail, 0)
                .min(c_max);
        col_min[c] = col_min[c].max(c_min);
        col_max[c] = col_max[c].max(c_max);
    }

    for c in 0..num_cols {
        if let Some(ew) = explicit_w[c] {
            let w = ew.max(0.0);
            col_min[c] = w;
            col_max[c] = w;
        } else {
            col_min[c] = col_min[c].max(0.0);
            col_max[c] = col_max[c].max(col_min[c]);
        }
    }

    for (idx, &(r_idx, ci, _r, c, _rspan, cspan)) in placed.iter().enumerate() {
        if cspan <= 1 {
            continue;
        }
        let (cid, ref cst_cow) = rows[r_idx].2[ci];
        let (cst, ovr) = match eff_cells.as_ref() {
            Some(ec) => (&ec[idx], Some(&ec[idx])),
            None => (cst_cow.as_ref(), cst_cow.owned_override()),
        };
        let req = cell_explicit_w(cid, cst);
        let mut c_max =
            intrinsic_width_inner(doc, styles, cid, ovr, ctx, measure_avail, 0).0;
        let c_min =
            min_content_width(doc, styles, cid, ovr, ctx, measure_avail, 0)
                .min(c_max);
        if let Some(ew) = req {
            c_max = c_max.max(ew);
        }
        let span_gap = sp_x * (cspan - 1) as f32;
        let span_min: f32 = col_min[c..c + cspan].iter().sum::<f32>() + span_gap;
        let span_max: f32 = col_max[c..c + cspan].iter().sum::<f32>() + span_gap;
        let auto_cols: Vec<usize> = (c..c + cspan).filter(|&k| explicit_w[k].is_none()).collect();
        let targets: Vec<usize> = if auto_cols.is_empty() {
            (c..c + cspan).collect()
        } else {
            auto_cols
        };
        if c_min > span_min && !targets.is_empty() {
            let share = (c_min - span_min) / targets.len() as f32;
            for &k in &targets {
                col_min[k] += share;
                col_max[k] = col_max[k].max(col_min[k]);
            }
        }
        if c_max > span_max && !targets.is_empty() {
            let new_span_max: f32 = col_max[c..c + cspan].iter().sum::<f32>() + span_gap;
            if c_max > new_span_max {
                let share = (c_max - new_span_max) / targets.len() as f32;
                for &k in &targets {
                    col_max[k] += share;
                }
            }
        }
    }

    let table_is_auto = table_st.width == SizeVal::Auto && table_st.width_calc().is_none();
    let total_sp_x = sp_x * (num_cols + 1) as f32;
    let avail_cols_w = (iw - total_sp_x).max(0.0);
    let sum_min: f32 = col_min.iter().sum();
    let sum_max: f32 = col_max.iter().sum();
    let mut col_widths = vec![0.0f32; num_cols];

    if table_is_auto && sum_max <= avail_cols_w {
        col_widths.copy_from_slice(&col_max);
    } else if !table_is_auto && sum_max <= avail_cols_w {
        col_widths.copy_from_slice(&col_max);
        let extra = (avail_cols_w - sum_max).max(0.0);
        if extra > 0.0 {
            let auto_cols: Vec<usize> = (0..num_cols).filter(|&c| explicit_w[c].is_none()).collect();
            let targets: Vec<usize> = if auto_cols.is_empty() {
                (0..num_cols).collect()
            } else {
                auto_cols
            };
            let weight_sum: f32 = targets.iter().map(|&c| col_max[c]).sum();
            if weight_sum > 0.0 {
                for &c in &targets {
                    col_widths[c] += extra * (col_max[c] / weight_sum);
                }
            } else if !targets.is_empty() {
                let share = extra / targets.len() as f32;
                for &c in &targets {
                    col_widths[c] += share;
                }
            }
        }
    } else if sum_min > avail_cols_w && sum_min > 0.0 {
        let scale = avail_cols_w.max(0.0) / sum_min;
        for c in 0..num_cols {
            col_widths[c] = (col_min[c] * scale).max(0.0);
        }
    } else {
        let rem = (avail_cols_w - sum_min).max(0.0);
        let diff_sum: f32 = (0..num_cols).map(|c| (col_max[c] - col_min[c]).max(0.0)).sum();
        for c in 0..num_cols {
            let d = (col_max[c] - col_min[c]).max(0.0);
            col_widths[c] = if diff_sum > 0.0 {
                col_min[c] + rem * (d / diff_sum)
            } else {
                col_min[c] + rem / num_cols.max(1) as f32
            };
        }
    }

    let mut col_x = vec![ix + sp_x; num_cols];
    let mut cx = ix + sp_x;
    for (i, &w) in col_widths.iter().enumerate() {
        col_x[i] = cx;
        cx += w + sp_x;
    }
    let table_w = if table_is_auto {
        (cx - ix).max(0.0)
    } else {
        (cx - ix).max(iw)
    };

    let mut laid = Vec::with_capacity(placed.len());
    let mut row_heights = vec![0.0f32; actual_rows];

    for (idx, &(r_idx, ci, r, c, rspan, cspan)) in placed.iter().enumerate() {
        let (cid, ref cst_cow) = rows[r_idx].2[ci];
        let cst_raw = match eff_cells.as_ref() {
            Some(ec) => &ec[idx],
            None => cst_cow.as_ref(),
        };
        let cell_w: f32 = col_widths[c..c + cspan].iter().sum::<f32>()
            + sp_x * (cspan.saturating_sub(1)) as f32;
        let cst_pad = with_resolved_padding(cst_raw, cell_w);
        let cst = cst_pad.as_ref();
        let mut cell_tmp = cst.clone();
        cell_tmp.width = SizeVal::Px(cell_w);
        if let Some(r) = cell_tmp.rare.as_deref_mut() { r.width_calc = None; }
        cell_tmp.min_width = SizeVal::Auto;
        if let Some(r) = cell_tmp.rare.as_deref_mut() { r.min_width_calc = None; }
        cell_tmp.max_width = SizeVal::Auto;
        if let Some(r) = cell_tmp.rare.as_deref_mut() { r.max_width_calc = None; }
        cell_tmp.box_sizing_border = true;
        cell_tmp.margin = Edges::default();
        cell_tmp.margin_auto_left = false;
        cell_tmp.margin_auto_right = false;
        let mut b = *layout_block(
            doc,
            styles,
            cid,
            &cell_tmp,
            col_x[c],
            0.0,
            cell_w,
            None,
            cb,
            vp,
            link_href,
            link_node,
            ctx,
            depth,
        );
        b.style = Rc::new(cst.clone());
        if rspan == 1 {
            row_heights[r] = row_heights[r].max(b.rect.h);
        }
        laid.push((b, r, c, rspan, cspan));
    }

    for &(ref b, r, _c, rspan, _cspan) in &laid {
        if rspan > 1 {
            let span_h: f32 = row_heights[r..r + rspan].iter().sum::<f32>()
                + sp_y * (rspan.saturating_sub(1)) as f32;
            if b.rect.h > span_h {
                let extra = (b.rect.h - span_h) / rspan as f32;
                for rh in &mut row_heights[r..r + rspan] {
                    *rh += extra;
                }
            }
        }
    }

    let mut row_y = vec![iy + sp_y; actual_rows];
    let mut cy = iy + sp_y;
    for (r, &rh) in row_heights.iter().enumerate() {
        row_y[r] = cy;
        cy += rh + sp_y;
    }

    for (r, (tr_id, rst_cow, _)) in rows.iter().enumerate() {
        let tr_id = *tr_id;
        let mut tr_style = rst_cow.as_ref().clone();
        if collapsed {
            tr_style.border_width = Edges::default();
        }
        let has_tr_paint = tr_style.background.is_visible()
            || !matches!(tr_style.background_image(), BackgroundImage::None)
            || tr_style.border_width.top > 0.0
            || tr_style.border_width.right > 0.0
            || tr_style.border_width.bottom > 0.0
            || tr_style.border_width.left > 0.0;
        if has_tr_paint {
            out.push(LayoutBox::leaf(
                tr_id,
                RectF {
                    x: ix + sp_x,
                    y: row_y[r],
                    w: (table_w - 2.0 * sp_x).max(0.0),
                    h: row_heights[r],
                },
                Rc::new(tr_style),
                BoxKind::Container,
            ));
        }
    }

    for (mut b, r, _c, rspan, _cspan) in laid {
        let dy = row_y[r] - b.rect.y;
        shift_box(&mut b, 0.0, dy);
        let new_h: f32 = row_heights[r..r + rspan].iter().sum::<f32>()
            + sp_y * (rspan.saturating_sub(1)) as f32;
        if (b.rect.h - new_h).abs() > 1e-4 {
            b.rect.h = new_h;
            refresh_sticky_bounds_on_resize(&mut b);
        }
        out.push(b);
    }
    (table_w, (cy - iy).max(0.0))
}

pub(crate) fn shift_box(b: &mut LayoutBox, dx: f32, dy: f32) {
    b.rect.x += dx;
    b.rect.y += dy;
    if let Some(sb) = &mut b.sticky_bounds {
        sb.x += dx;
        sb.y += dy;
    }
    let establishes_abs_cb = b.style.position != Position::Static || establishes_fixed_cb(&b.style);
    let establishes_fixed_cb_here = establishes_fixed_cb(&b.style);
    for c in &mut b.children {
        shift_box_child(c, dx, dy, establishes_abs_cb, establishes_fixed_cb_here);
    }
}

fn shift_box_child(
    b: &mut LayoutBox,
    dx: f32,
    dy: f32,
    inside_abs_cb: bool,
    inside_fixed_cb: bool,
) {
    if b.style.position == Position::Fixed && !inside_fixed_cb {
        return;
    }
    if b.style.position == Position::Absolute && !inside_abs_cb {
        return;
    }
    b.rect.x += dx;
    b.rect.y += dy;
    if let Some(sb) = &mut b.sticky_bounds {
        sb.x += dx;
        sb.y += dy;
    }
    let next_abs_cb = inside_abs_cb || b.style.position != Position::Static || establishes_fixed_cb(&b.style);
    let next_fixed_cb = inside_fixed_cb || establishes_fixed_cb(&b.style);
    for c in &mut b.children {
        shift_box_child(c, dx, dy, next_abs_cb, next_fixed_cb);
    }
}

fn button_is_container(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
) -> bool {
    !matches!(st.display, Display::Inline | Display::InlineBlock)
        || effective_children(doc, Some(styles), id)
            .into_iter()
            .any(|cid| matches!(doc.nodes[cid.0].kind, NodeKind::Element(_)))
}

fn is_control_or_inline(tag: &str, d: Display) -> bool {
    if matches!(tag, "img" | "svg" | "video" | "audio" | "canvas" | "iframe")
        && matches!(
            d,
            Display::Block | Display::Flex | Display::Grid | Display::Table | Display::ListItem
        )
    {
        return false;
    }
    if tag == "button" && !d.is_inline_level() {
        return false;
    }
    matches!(tag, "img" | "svg" | "video" | "audio" | "canvas" | "iframe" | "input" | "button" | "textarea" | "select")
        || d.is_inline_level()
}

fn clamp_form_control_dims(st: &ComputedStyle, mut w: f32, mut h: f32, avail_w: f32, avail_h: Option<f32>) -> (f32, f32) {
    let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let pad_y = st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    if let Some(mw) = resolve_opt_len_calc(st.max_width, st.max_width_calc(), Some(avail_w)) {
        w = w.min(if st.box_sizing_border { mw.max(pad_x) } else { mw + pad_x });
    }
    if let Some(mn) = resolve_opt_len_calc(st.min_width, st.min_width_calc(), Some(avail_w)) {
        w = w.max(if st.box_sizing_border { mn.max(pad_x) } else { mn + pad_x });
    }
    if let Some(mh) = resolve_opt_len_calc(st.max_height, st.max_height_calc(), avail_h) {
        h = h.min(if st.box_sizing_border { mh.max(pad_y) } else { mh + pad_y });
    }
    if let Some(mnh) = resolve_opt_len_calc(st.min_height, st.min_height_calc(), avail_h) {
        h = h.max(if st.box_sizing_border { mnh.max(pad_y) } else { mnh + pad_y });
    }
    (w.max(0.0), h.max(0.0))
}

fn resolve_leaf_button_dims(st: &ComputedStyle, tw: f32, th: f32, min_auto_w: f32, avail_w: f32, avail_h: Option<f32>) -> (f32, f32) {
    let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let pad_y = st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    let w = if let Some(ew) = resolve_opt_len_calc(st.width, st.width_calc(), Some(avail_w)) {
        if st.box_sizing_border { ew.max(pad_x) } else { ew + pad_x }
    } else {
        (tw + pad_x).max(min_auto_w)
    };
    let h = if let Some(eh) = resolve_opt_len_calc(st.height, st.height_calc(), avail_h) {
        if st.box_sizing_border { eh.max(pad_y) } else { eh + pad_y }
    } else {
        th + pad_y
    };
    clamp_form_control_dims(st, w, h, avail_w, avail_h)
}

fn build_form_control_box(
    doc: &Document,
    id: NodeId,
    e: &crate::web::dom::ElemData,
    st: &ComputedStyle,
    cb: RectF,
    ctx: &BuildCtx<'_>,
) -> Option<LayoutBox> {
    match e.tag.as_str() {
        "input" => {
            let kind = e.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            if kind == "hidden" {
                return None;
            }
            if kind == "checkbox" || kind == "radio" {
                return Some(LayoutBox::leaf(
                    id,
                    RectF { x: 0.0, y: 0.0, w: 18.0, h: 18.0 },
                    Rc::new(st.clone()),
                    BoxKind::Checkbox { checked: e.checked, radio: kind == "radio" },
                ));
            }
            if kind == "submit" || kind == "button" || kind == "reset" {
                let label = if e.value.is_empty() { "Submit".to_string() } else { e.value.clone() };
                let (tw, th) = ctx.metrics.measure(&label, st.font_size, st.font_weight, st.font_italic, st.font_mono, &st.font_family);
                let (w, h) = resolve_leaf_button_dims(st, tw, th, 56.0, cb.w, None);
                return Some(LayoutBox::leaf(
                    id,
                    RectF { x: 0.0, y: 0.0, w, h },
                    Rc::new(st.clone()),
                    BoxKind::Button { label },
                ));
            }
            if kind == "image" {
                let alt = e.get_attr("alt").unwrap_or("").to_string();
                if let Some(src) = e.get_attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                    let (mut w, mut h) = compute_img_size(st, src, 1.0, cb.w, None, ctx.img_sizes);
                    if st.width_calc().is_none() && matches!(st.width, SizeVal::Auto) {
                        if let Some(aw) = e.get_attr("width").and_then(parse_attr_len) {
                            w = aw;
                        }
                    }
                    if st.height_calc().is_none() && matches!(st.height, SizeVal::Auto) {
                        if let Some(ah) = e.get_attr("height").and_then(parse_attr_len) {
                            h = ah;
                        }
                    }
                    let mut img_st = st.clone();
                    img_st.cursor = CursorKind::Pointer;
                    return Some(LayoutBox::leaf(
                        id,
                        RectF { x: 0.0, y: 0.0, w, h },
                        Rc::new(img_st),
                        BoxKind::Image {
                            src: src.to_string(),
                            alt,
                            link_href: None,
                            link_node: None,
                        },
                    ));
                }
                let label = if alt.trim().is_empty() { "Submit".to_string() } else { alt };
                let (tw, th) = ctx.metrics.measure(&label, st.font_size, st.font_weight, st.font_italic, st.font_mono, &st.font_family);
                let (w, h) = resolve_leaf_button_dims(st, tw, th, 56.0, cb.w, None);
                return Some(LayoutBox::leaf(
                    id,
                    RectF { x: 0.0, y: 0.0, w, h },
                    Rc::new(st.clone()),
                    BoxKind::Button { label },
                ));
            }
            if kind == "file" {
                let files = doc.get_file_input(id);
                let value = match files.len() {
                    0 => "Choose File".to_string(),
                    1 => format!("Choose File · {}", files[0].name),
                    n => format!("Choose File · {} (+{})", files[0].name, n - 1),
                };
                let raw_w = resolve_opt_len_calc(st.width, st.width_calc(), Some(cb.w)).unwrap_or(240.0);
                let raw_h = resolve_opt_len_calc(st.height, st.height_calc(), None)
                    .unwrap_or(st.font_size * 1.4 + 10.0);
                let (w, h) = clamp_form_control_dims(st, raw_w, raw_h, cb.w, None);
                return Some(LayoutBox::leaf(
                    id,
                    RectF { x: 0.0, y: 0.0, w, h },
                    Rc::new(st.clone()),
                    BoxKind::Input {
                        value,
                        placeholder: String::new(),
                        password: false,
                        focused: ctx.focused == Some(id),
                        multiline: false,
                        input_kind: 3,
                    },
                ));
            }
            let (input_kind, def_w, def_h) = match kind.as_str() {
                "range" => (1u8, 150.0, 24.0),
                "color" => (2u8, 44.0, 28.0),
                _ => (0u8, 210.0, st.font_size * 1.4 + 10.0),
            };
            let raw_w = resolve_opt_len_calc(st.width, st.width_calc(), Some(cb.w)).unwrap_or(def_w);
            let raw_h = resolve_opt_len_calc(st.height, st.height_calc(), None).unwrap_or(def_h);
            let (w, h) = clamp_form_control_dims(st, raw_w, raw_h, cb.w, None);
            let placeholder = if input_kind == 1 {
                let min_s = e.get_attr("min").map(str::trim).filter(|s| !s.is_empty()).unwrap_or("0");
                let max_s = e.get_attr("max").map(str::trim).filter(|s| !s.is_empty()).unwrap_or("100");
                format!("{min_s}:{max_s}")
            } else {
                e.get_attr("placeholder").unwrap_or("").to_string()
            };
            Some(LayoutBox::leaf(
                id,
                RectF { x: 0.0, y: 0.0, w, h },
                Rc::new(st.clone()),
                BoxKind::Input {
                    value: e.value.clone(),
                    placeholder,
                    password: kind == "password",
                    focused: ctx.focused == Some(id),
                    multiline: false,
                    input_kind,
                },
            ))
        }
        "textarea" => {
            let raw_w = resolve_opt_len_calc(st.width, st.width_calc(), Some(cb.w)).unwrap_or(280.0);
            let raw_h = resolve_opt_len_calc(st.height, st.height_calc(), None).unwrap_or(76.0);
            let (w, h) = clamp_form_control_dims(st, raw_w, raw_h, cb.w, None);
            Some(LayoutBox::leaf(
                id,
                RectF { x: 0.0, y: 0.0, w, h },
                Rc::new(st.clone()),
                BoxKind::Input {
                    value: e.value.clone(),
                    placeholder: e.get_attr("placeholder").unwrap_or("").to_string(),
                    password: false,
                    focused: ctx.focused == Some(id),
                    multiline: true,
                    input_kind: 0,
                },
            ))
        }
        "select" => {
            let mut options = Vec::new();
            collect_select_options(doc, id, &mut options);
            let selected_label = doc
                .selected_option_node(id)
                .map(|oid| doc.text_content(oid).trim().to_string())
                .unwrap_or_default();
            let raw_w = resolve_opt_len_calc(st.width, st.width_calc(), Some(cb.w)).unwrap_or_else(|| {
                let max_w = options
                    .iter()
                    .map(|text| {
                        ctx.metrics
                            .measure(text, st.font_size, st.font_weight, st.font_italic, st.font_mono, &st.font_family)
                            .0
                    })
                    .fold(0.0_f32, f32::max);
                (max_w + 36.0).clamp(90.0, 280.0)
            });
            let raw_h = resolve_opt_len_calc(st.height, st.height_calc(), None)
                .unwrap_or(st.font_size * 1.4 + 10.0);
            let (w, h) = clamp_form_control_dims(st, raw_w, raw_h, cb.w, None);
            Some(LayoutBox::leaf(
                id,
                RectF { x: 0.0, y: 0.0, w, h },
                Rc::new(st.clone()),
                BoxKind::Select { selected_label },
            ))
        }
        "button" => {
            let label = doc.text_content(id).trim().to_string();
            let (tw, th) = ctx.metrics.measure(&label, st.font_size, st.font_weight, st.font_italic, st.font_mono, &st.font_family);
            let (w, h) = resolve_leaf_button_dims(st, tw, th, 52.0, cb.w, None);
            Some(LayoutBox::leaf(
                id,
                RectF { x: 0.0, y: 0.0, w, h },
                Rc::new(st.clone()),
                BoxKind::Button { label },
            ))
        }
        _ => None,
    }
}

enum InlineItem {
    Text { node: NodeId, text: String, style: Rc<ComputedStyle>, link_href: Option<String>, link_node: Option<NodeId> },
    Leaf(LayoutBox),
    Break { line_h: f32 },
    Gap(f32),
}

#[allow(clippy::too_many_arguments)]
fn collect_inline_elem(
    doc: &Document,
    styles: &[Rc<ComputedStyle>],
    id: NodeId,
    st: &ComputedStyle,
    avail_w: f32,
    avail_h: Option<f32>,
    cb: RectF,
    vp: RectF,
    parent_href: Option<&str>,
    parent_link: Option<NodeId>,
    ctx: &BuildCtx<'_>,
    out: &mut Vec<InlineItem>,
    depth: usize,
) {
    if depth > MAX_LAYOUT_DEPTH
        || st.display == Display::None
        || matches!(st.position, Position::Absolute | Position::Fixed)
    {
        return;
    }
    let Some(e) = doc.elem(id) else { return };
    let st_pad = with_resolved_padding(st, avail_w);
    let st = st_pad.as_ref();
    let own_link = if e.tag == "a" {
        e.get_attr("href").map(|h| (h, id))
    } else {
        None
    }
    .or_else(|| contents_ancestor_link(doc, styles, id));
    let href = own_link.map(|(h, _)| h).or(parent_href);
    let lnode = own_link.map(|(_, n)| n).or(parent_link);
    let is_container_btn = e.tag == "button" && button_is_container(doc, styles, id, st);

    if (matches!(st.display, Display::InlineBlock | Display::InlineFlex | Display::InlineGrid)
        && !matches!(e.tag.as_str(), "img" | "svg" | "video" | "audio" | "canvas" | "iframe" | "input" | "button" | "textarea" | "select"))
        || is_container_btn
    {
        let has_definite_w = st.width_calc().is_some() || !matches!(st.width, SizeVal::Auto);
        let has_ar_from_h = st.aspect_ratio.is_some_and(|r| r.is_finite() && r > 0.0)
            && (st.height_calc().is_some() || !matches!(st.height, SizeVal::Auto));
        let b = if has_definite_w || has_ar_from_h {
            *layout_block(doc, styles, id, st, 0.0, 0.0, avail_w, avail_h, cb, vp, href, lnode, ctx, depth)
        } else {
            let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
            let est_w = clamp_box_width(
                intrinsic_width(doc, styles, id, ctx, avail_w).max(pad_x),
                avail_w,
                st,
            );
            let mut tmp = st.clone();
            tmp.width = SizeVal::Px(est_w);
            if let Some(r) = tmp.rare.as_deref_mut() { r.width_calc = None; }
            tmp.min_width = SizeVal::Auto;
            if let Some(r) = tmp.rare.as_deref_mut() { r.min_width_calc = None; }
            tmp.max_width = SizeVal::Auto;
            if let Some(r) = tmp.rare.as_deref_mut() { r.max_width_calc = None; }
            tmp.box_sizing_border = true;
            let mut lb = *layout_block(doc, styles, id, &tmp, 0.0, 0.0, avail_w, avail_h, cb, vp, href, lnode, ctx, depth);
            lb.style = Rc::new(st.clone());
            lb
        };
        out.push(InlineItem::Leaf(b));
        return;
    }

    let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let pad_y = st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    match e.tag.as_str() {
        "img" => {
            let (src, density) = doc
                .effective_img_src_with_density(id, 1.0)
                .unwrap_or_else(|| (String::new(), 1.0));
            let alt = e.get_attr("alt").unwrap_or("").to_string();
            let (w, h) = compute_img_size(st, &src, density, avail_w, avail_h, ctx.img_sizes);
            out.push(InlineItem::Leaf(LayoutBox::leaf(
                id,
                RectF { x: 0.0, y: 0.0, w: w + pad_x, h: h + pad_y },
                Rc::new(st.clone()),
                BoxKind::Image { src, alt, link_href: href.map(String::from), link_node: lnode },
            )));
            return;
        }
        "svg" | "video" | "audio" | "canvas" | "iframe" => {
            if let Some((kind, w, h)) =
                replaced_kind_and_size(doc, styles, id, st, e.tag.as_str(), avail_w, avail_h, href, lnode, ctx.video_sizes)
            {
                out.push(InlineItem::Leaf(LayoutBox::leaf(
                    id,
                    RectF { x: 0.0, y: 0.0, w: w + pad_x, h: h + pad_y },
                    Rc::new(st.clone()),
                    kind,
                )));
            }
            return;
        }
        "input" | "textarea" | "select" | "button" => {
            let form_cb = RectF { w: avail_w, ..cb };
            if let Some(b) = build_form_control_box(doc, id, e, st, form_cb, ctx) {
                out.push(InlineItem::Leaf(b));
            }
            return;
        }
        _ => {}
    }

    let start_edge = (if st.margin_auto_left { 0.0 } else { st.margin.left })
        + st.border_width.left
        + st.padding.left;
    if start_edge != 0.0 {
        out.push(InlineItem::Gap(start_edge));
    }

    if let Some((pst, ptext)) = ctx.pseudos.and_then(|p| p.before.get(&id)).and_then(|ps| pseudo_visible_content(ps).map(|s| (ps.as_ref(), s))) {
        if !matches!(pst.position, Position::Absolute | Position::Fixed) {
            if pseudo_is_box(pst, ptext) {
                let pb = build_pseudo_box(id, pst, ptext, 0.0, 0.0, avail_w, avail_h, href, lnode, ctx.metrics);
                out.push(InlineItem::Leaf(pb));
            } else {
                out.push(InlineItem::Text {
                    node: id,
                    text: ptext.to_string(),
                    style: Rc::new(ComputedStyle::inherit_from(pst)),
                    link_href: href.map(String::from),
                    link_node: lnode,
                });
            }
        }
    }

    for cid in layout_children(doc, styles, id) {
        match &doc.nodes[cid.0].kind {
            NodeKind::Text(t) => {
                let tst = text_node_style(doc, styles, cid, st);
                let (thref, tlink) = if let Some((h, n)) = contents_ancestor_link(doc, styles, cid) {
                    (Some(h), Some(n))
                } else {
                    (href, lnode)
                };
                let s = normalize_ws(t, tst.white_space);
                if !s.is_empty() {
                    out.push(InlineItem::Text {
                        node: cid,
                        text: s,
                        style: tst,
                        link_href: thref.map(String::from),
                        link_node: tlink,
                    });
                }
            }
            NodeKind::Element(ce) => {
                let cst_cow = resolve_child_style(doc, styles, cid, st, ctx);
                let cst = cst_cow.as_ref();
                if cst.display == Display::None
                    || matches!(cst.position, Position::Absolute | Position::Fixed)
                {
                    continue;
                }
                if ce.tag == "br" {
                    out.push(InlineItem::Break { line_h: st.font_size * st.line_height });
                } else if !is_control_or_inline(ce.tag.as_str(), cst.display) {
                    let b = *layout_block(doc, styles, cid, cst, 0.0, 0.0, avail_w, avail_h, cb, vp, href, lnode, ctx, depth + 1);
                    out.push(InlineItem::Leaf(b));
                } else {
                    collect_inline_elem(doc, styles, cid, cst, avail_w, avail_h, cb, vp, href, lnode, ctx, out, depth + 1);
                }
            }
            _ => {}
        }
    }

    if let Some((pst, ptext)) = ctx.pseudos.and_then(|p| p.after.get(&id)).and_then(|ps| pseudo_visible_content(ps).map(|s| (ps.as_ref(), s))) {
        if !matches!(pst.position, Position::Absolute | Position::Fixed) {
            if pseudo_is_box(pst, ptext) {
                let pb = build_pseudo_box(id, pst, ptext, 0.0, 0.0, avail_w, avail_h, href, lnode, ctx.metrics);
                out.push(InlineItem::Leaf(pb));
            } else {
                out.push(InlineItem::Text {
                    node: id,
                    text: ptext.to_string(),
                    style: Rc::new(ComputedStyle::inherit_from(pst)),
                    link_href: href.map(String::from),
                    link_node: lnode,
                });
            }
        }
    }

    let end_edge = st.padding.right
        + st.border_width.right
        + (if st.margin_auto_right { 0.0 } else { st.margin.right });
    if end_edge != 0.0 {
        out.push(InlineItem::Gap(end_edge));
    }
}

fn can_coalesce_text_runs(a: &LayoutBox, b: &LayoutBox) -> bool {
    if a.node != b.node {
        return false;
    }
    let (
        BoxKind::TextRun { link_href: ah, link_node: an, .. },
        BoxKind::TextRun { link_href: bh, link_node: bn, .. },
    ) = (&a.kind, &b.kind)
    else {
        return false;
    };
    if an != bn || ah != bh {
        return false;
    }
    if (b.rect.x - (a.rect.x + a.rect.w)).abs() >= 1.5 || (b.rect.y - a.rect.y).abs() >= 0.5 {
        return false;
    }
    let (sa, sb) = (&a.style, &b.style);
    sa.color == sb.color
        && sa.font_size.to_bits() == sb.font_size.to_bits()
        && sa.font_weight == sb.font_weight
        && sa.font_bold == sb.font_bold
        && sa.font_italic == sb.font_italic
        && sa.font_mono == sb.font_mono
        && sa.text_deco == sb.text_deco
        && sa.font_family == sb.font_family
        && sa.background == sb.background
        && sa.opacity.to_bits() == sb.opacity.to_bits()
        && sa.visibility == sb.visibility
        && sa.cursor == sb.cursor
        && sa.text_overflow_ellipsis == sb.text_overflow_ellipsis
}

fn coalesce_line_text_runs(line: Vec<LayoutBox>) -> Vec<LayoutBox> {
    if line.len() < 2 {
        return line;
    }
    let mut merged: Vec<LayoutBox> = Vec::with_capacity(line.len());
    for b in line {
        if let Some(prev) = merged.last_mut() {
            if can_coalesce_text_runs(prev, &b) {
                if let (
                    BoxKind::TextRun { text: prev_text, .. },
                    BoxKind::TextRun { text: next_text, .. },
                ) = (&mut prev.kind, &b.kind)
                {
                    prev_text.push_str(next_text);
                    prev.rect.w = (b.rect.x + b.rect.w) - prev.rect.x;
                    prev.rect.h = prev.rect.h.max(b.rect.h);
                    continue;
                }
            }
        }
        merged.push(b);
    }
    merged
}

#[allow(clippy::too_many_arguments)]
fn wrap_inline_items(
    items: &[InlineItem],
    start_x: f32,
    start_y: f32,
    max_w: f32,
    floats: &[FloatRect],
    align: TextAlign,
    max_lines: Option<usize>,
    metrics: &dyn TextMetrics,
    out: &mut Vec<LayoutBox>,
) -> (f32, usize) {
    if max_lines == Some(0) {
        return (0.0, 0);
    }

    struct WrapState {
        cy: f32,
        line_x: f32,
        line_max_w: f32,
        avail: f32,
        has_overlap: bool,
        cur_line: Vec<LayoutBox>,
        cur_w: f32,
        cur_h: f32,
        lines_committed: usize,
    }

    fn strip_trailing_spaces(cur_line: &mut Vec<LayoutBox>, cur_w: &mut f32) {
        while cur_line.last().is_some_and(|b| {
            b.style.white_space != WhiteSpace::Pre
                && matches!(&b.kind, BoxKind::TextRun { text, .. } if text == " " || text == "\t")
        }) {
            if let Some(sp) = cur_line.pop() {
                *cur_w = (*cur_w - sp.rect.w).max(0.0);
            }
        }
    }

    fn has_more_inline_content(rest: &[InlineItem]) -> bool {
        rest.iter().any(|it| match it {
            InlineItem::Text { text, style, .. } => {
                if style.white_space.preserves_spaces() {
                    !text.is_empty()
                } else if style.white_space.preserves_newlines() {
                    text.contains('\n') || !text.trim().is_empty()
                } else {
                    !text.trim().is_empty()
                }
            }
            InlineItem::Leaf(_) | InlineItem::Break { .. } => true,
            InlineItem::Gap(_) => false,
        })
    }

    let base_w = max_w.max(0.0);
    let (init_x, init_w, init_ov) = float_span_at(floats, start_y, start_x, base_w);
    let mut ws = WrapState {
        cy: start_y,
        line_x: init_x,
        line_max_w: init_w,
        avail: init_w,
        has_overlap: init_ov,
        cur_line: Vec::new(),
        cur_w: 0.0,
        cur_h: 0.0,
        lines_committed: 0,
    };

    let append_ellipsis_to_line = |ws: &mut WrapState| {
        strip_trailing_spaces(&mut ws.cur_line, &mut ws.cur_w);
        let (ell_node, ell_style, ell_href, ell_link) = ws
            .cur_line
            .iter()
            .rev()
            .find_map(|b| match &b.kind {
                BoxKind::TextRun { link_href, link_node, .. } => {
                    Some((b.node, b.style.clone(), link_href.clone(), *link_node))
                }
                _ => None,
            })
            .or_else(|| {
                ws.cur_line
                    .last()
                    .map(|b| (b.node, b.style.clone(), None, None))
            })
            .unwrap_or_else(|| (NodeId(0), Rc::new(ComputedStyle::default()), None, None));
        let (ell_w, _) = metrics.measure(
            "…",
            ell_style.font_size,
            ell_style.font_weight,
            ell_style.font_italic,
            ell_style.font_mono,
            &ell_style.font_family,
        );
        let ell_lh = ell_style.font_size * ell_style.line_height;
        let budget = (ws.line_max_w - ell_w).max(0.0);
        while ws.cur_w > budget + 0.01 && !ws.cur_line.is_empty() {
            let mut pop_last = false;
            if let Some(last) = ws.cur_line.last_mut() {
                if let BoxKind::TextRun { text, .. } = &mut last.kind {
                    if last.rect.x <= budget + 0.01 {
                        let rem_w = (budget - last.rect.x).max(0.0);
                        let mut keep_end = 0usize;
                        let mut keep_w = 0.0f32;
                        for (idx, ch) in text.char_indices() {
                            let next_end = idx + ch.len_utf8();
                            let slice = &text[..next_end];
                            let (sw, _) = metrics.measure(
                                slice,
                                last.style.font_size,
                                last.style.font_weight,
                                last.style.font_italic,
                                last.style.font_mono,
                                &last.style.font_family,
                            );
                            if sw <= rem_w + 0.01 {
                                keep_end = next_end;
                                keep_w = sw;
                            } else {
                                break;
                            }
                        }
                        let trimmed_len = text[..keep_end].trim_end().len();
                        if trimmed_len > 0 {
                            text.truncate(trimmed_len);
                            let final_w = if trimmed_len < keep_end {
                                metrics
                                    .measure(
                                        text,
                                        last.style.font_size,
                                        last.style.font_weight,
                                        last.style.font_italic,
                                        last.style.font_mono,
                                        &last.style.font_family,
                                    )
                                    .0
                            } else {
                                keep_w
                            };
                            last.rect.w = final_w;
                            ws.cur_w = last.rect.x + final_w;
                            break;
                        } else {
                            pop_last = true;
                        }
                    } else {
                        pop_last = true;
                    }
                } else {
                    pop_last = true;
                }
            }
            if pop_last {
                ws.cur_line.pop();
                ws.cur_w = ws.cur_line.last().map_or(0.0, |b| b.rect.x + b.rect.w);
            }
        }
        strip_trailing_spaces(&mut ws.cur_line, &mut ws.cur_w);
        let mut pop_empty = false;
        if let Some(last) = ws.cur_line.last_mut() {
            if let BoxKind::TextRun { text, .. } = &mut last.kind {
                if last.style.white_space != WhiteSpace::Pre {
                    let trimmed_len = text.trim_end().len();
                    if trimmed_len < text.len() {
                        text.truncate(trimmed_len);
                        if text.is_empty() {
                            pop_empty = true;
                        } else {
                            let nw = metrics
                                .measure(
                                    text,
                                    last.style.font_size,
                                    last.style.font_weight,
                                    last.style.font_italic,
                                    last.style.font_mono,
                                    &last.style.font_family,
                                )
                                .0;
                            last.rect.w = nw;
                            ws.cur_w = last.rect.x + nw;
                        }
                    }
                }
            }
        }
        if pop_empty {
            ws.cur_line.pop();
            ws.cur_w = ws.cur_line.last().map_or(0.0, |b| b.rect.x + b.rect.w);
        }
        ws.cur_line.push(LayoutBox::leaf(
            ell_node,
            RectF { x: ws.cur_w, y: 0.0, w: ell_w, h: ell_lh },
            ell_style,
            BoxKind::TextRun {
                text: "…".to_string(),
                link_href: ell_href,
                link_node: ell_link,
            },
        ));
        ws.cur_w += ell_w;
        ws.cur_h = ws.cur_h.max(ell_lh);
    };

    let commit_line = |ws: &mut WrapState, out: &mut Vec<LayoutBox>, fallback_h: f32| {
        strip_trailing_spaces(&mut ws.cur_line, &mut ws.cur_w);
        let lh = if ws.cur_h > 0.0 { ws.cur_h } else { fallback_h };
        let line = coalesce_line_text_runs(std::mem::take(&mut ws.cur_line));
        let align_w = ws.line_max_w.max(0.0);
        let dx = match align {
            TextAlign::Center => ((align_w - ws.cur_w) * 0.5).max(0.0),
            TextAlign::Right => (align_w - ws.cur_w).max(0.0),
            TextAlign::Left => 0.0,
        };
        for mut b in line {
            let bh = b.rect.h;
            shift_box(&mut b, ws.line_x + dx, ws.cy + (lh - bh) * 0.5);
            out.push(b);
        }
        ws.cy += lh;
        ws.lines_committed += 1;
        ws.cur_w = 0.0;
        ws.cur_h = 0.0;
        let (lx, lw, ov) = float_span_at(floats, ws.cy, start_x, base_w);
        ws.line_x = lx;
        ws.line_max_w = lw;
        ws.has_overlap = ov;
        ws.avail = lw;
    };

    let drop_if_blocked = |ws: &mut WrapState, needed_w: f32| {
        if floats.is_empty() || !ws.cur_line.is_empty() {
            return;
        }
        for _ in 0..floats.len() {
            if !ws.has_overlap || needed_w <= ws.line_max_w + 0.5 {
                break;
            }
            if needed_w > base_w + 0.5 && ws.line_max_w >= 40.0 {
                break;
            }
            let next_y = floats
                .iter()
                .filter(|f| ws.cy >= f.y && ws.cy < f.y + f.h)
                .map(|f| f.y + f.h)
                .fold(f32::INFINITY, f32::min);
            if !next_y.is_finite() || next_y <= ws.cy {
                break;
            }
            ws.cy = next_y;
            let (lx, lw, ov) = float_span_at(floats, ws.cy, start_x, base_w);
            ws.line_x = lx;
            ws.line_max_w = lw;
            ws.has_overlap = ov;
            ws.avail = lw;
        }
    };

    let at_clamp_limit = |ws: &WrapState| max_lines.is_some_and(|lim| ws.lines_committed + 1 >= lim);
    let mut clamped = false;

    'items: for (item_idx, item) in items.iter().enumerate() {
        match item {
            InlineItem::Break { line_h } => {
                if at_clamp_limit(&ws) && has_more_inline_content(&items[item_idx + 1..]) {
                    append_ellipsis_to_line(&mut ws);
                    commit_line(&mut ws, out, *line_h);
                    clamped = true;
                    break 'items;
                }
                commit_line(&mut ws, out, *line_h);
                if max_lines.is_some_and(|lim| ws.lines_committed >= lim) {
                    clamped = true;
                    break 'items;
                }
            }
            InlineItem::Gap(w) => {
                ws.cur_w = (ws.cur_w + *w).max(0.0);
            }
            InlineItem::Leaf(b) => {
                if !ws.cur_line.is_empty() && ws.cur_w + b.rect.w > ws.avail {
                    if at_clamp_limit(&ws) {
                        append_ellipsis_to_line(&mut ws);
                        commit_line(&mut ws, out, 20.0);
                        clamped = true;
                        break 'items;
                    }
                    commit_line(&mut ws, out, 20.0);
                }
                drop_if_blocked(&mut ws, b.rect.w);
                let mut lb = b.clone();
                let dx = ws.cur_w - lb.rect.x;
                let dy = -lb.rect.y;
                shift_box(&mut lb, dx, dy);
                ws.cur_w += lb.rect.w + 4.0;
                ws.cur_h = ws.cur_h.max(lb.rect.h + 2.0);
                ws.cur_line.push(lb);
            }
            InlineItem::Text { node, text, style, link_href, link_node } => {
                let lh = style.font_size * style.line_height;
                if style.white_space == WhiteSpace::Pre {
                    for (li, seg) in text.split('\n').enumerate() {
                        if li > 0 {
                            if at_clamp_limit(&ws) {
                                append_ellipsis_to_line(&mut ws);
                                commit_line(&mut ws, out, lh);
                                clamped = true;
                                break 'items;
                            }
                            commit_line(&mut ws, out, lh);
                        }
                        if !seg.is_empty() {
                            let (tw, _) = metrics.measure(seg, style.font_size, style.font_weight, style.font_italic, style.font_mono, &style.font_family);
                            ws.cur_line.push(LayoutBox::leaf(
                                *node,
                                RectF { x: ws.cur_w, y: 0.0, w: tw, h: lh },
                                style.clone(),
                                BoxKind::TextRun { text: seg.to_string(), link_href: link_href.clone(), link_node: *link_node },
                            ));
                            ws.cur_w += tw;
                            ws.cur_h = ws.cur_h.max(lh);
                        }
                    }
                    continue;
                }

                if style.white_space == WhiteSpace::NoWrap {
                    if !text.is_empty() && !(ws.cur_line.is_empty() && text == " ") {
                        let (tw, _) = metrics.measure(text, style.font_size, style.font_weight, style.font_italic, style.font_mono, &style.font_family);
                        drop_if_blocked(&mut ws, tw);
                        ws.cur_line.push(LayoutBox::leaf(
                            *node,
                            RectF { x: ws.cur_w, y: 0.0, w: tw, h: lh },
                            style.clone(),
                            BoxKind::TextRun { text: text.clone(), link_href: link_href.clone(), link_node: *link_node },
                        ));
                        ws.cur_w += tw;
                        ws.cur_h = ws.cur_h.max(lh);
                    }
                    continue;
                }

                let preserves_spaces = style.white_space.preserves_spaces();
                let preserves_newlines = style.white_space.preserves_newlines();
                for (li, seg) in text.split('\n').enumerate() {
                    if preserves_newlines && li > 0 {
                        if at_clamp_limit(&ws) {
                            append_ellipsis_to_line(&mut ws);
                            commit_line(&mut ws, out, lh);
                            clamped = true;
                            break 'items;
                        }
                        commit_line(&mut ws, out, lh);
                    }
                    for token in split_words(seg) {
                        let is_ws = token == " " || token == "\t";
                        let (tw, _) = metrics.measure(token, style.font_size, style.font_weight, style.font_italic, style.font_mono, &style.font_family);
                        if !ws.cur_line.is_empty() && !is_ws && ws.cur_w + tw > ws.avail {
                            if at_clamp_limit(&ws) {
                                append_ellipsis_to_line(&mut ws);
                                commit_line(&mut ws, out, lh);
                                clamped = true;
                                break 'items;
                            }
                            commit_line(&mut ws, out, lh);
                        }
                        if ws.cur_line.is_empty() && is_ws && !preserves_spaces {
                            continue;
                        }
                        if !is_ws {
                            drop_if_blocked(&mut ws, tw);
                        }
                        if !is_ws && tw > ws.avail && token.chars().count() > 24 {
                            let mut rest = token;
                            while !rest.is_empty() {
                                let mut split_at = 0usize;
                                let mut chunk_w = 0.0f32;
                                for (idx, ch) in rest.char_indices() {
                                    let next_end = idx + ch.len_utf8();
                                    let (cw, _) = metrics.measure(
                                        &rest[..next_end],
                                        style.font_size,
                                        style.font_weight,
                                        style.font_italic,
                                        style.font_mono,
                                        &style.font_family,
                                    );
                                    if split_at > 0 && cw > ws.avail {
                                        break;
                                    }
                                    split_at = next_end;
                                    chunk_w = cw;
                                }
                                let chunk = &rest[..split_at];
                                ws.cur_line.push(LayoutBox::leaf(
                                    *node,
                                    RectF { x: ws.cur_w, y: 0.0, w: chunk_w, h: lh },
                                    style.clone(),
                                    BoxKind::TextRun { text: chunk.to_string(), link_href: link_href.clone(), link_node: *link_node },
                                ));
                                ws.cur_w += chunk_w;
                                ws.cur_h = ws.cur_h.max(lh);
                                rest = &rest[split_at..];
                                if !rest.is_empty() {
                                    if at_clamp_limit(&ws) {
                                        append_ellipsis_to_line(&mut ws);
                                        commit_line(&mut ws, out, lh);
                                        clamped = true;
                                        break 'items;
                                    }
                                    commit_line(&mut ws, out, lh);
                                }
                            }
                            continue;
                        }
                        ws.cur_line.push(LayoutBox::leaf(
                            *node,
                            RectF { x: ws.cur_w, y: 0.0, w: tw, h: lh },
                            style.clone(),
                            BoxKind::TextRun { text: token.to_string(), link_href: link_href.clone(), link_node: *link_node },
                        ));
                        ws.cur_w += tw;
                        ws.cur_h = ws.cur_h.max(lh);
                    }
                }
            }
        }
    }
    if !clamped && !ws.cur_line.is_empty() {
        commit_line(&mut ws, out, 20.0);
    }

    ((ws.cy - start_y).max(0.0), ws.lines_committed)
}

#[inline]
fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xFF00..=0xFFEF
    )
}

fn split_words(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut word_start: Option<usize> = None;
    for (i, ch) in s.char_indices() {
        if ch == ' ' || ch == '\t' {
            if let Some(ws) = word_start.take() {
                out.push(&s[ws..i]);
            }
            out.push(&s[i..i + 1]);
        } else if is_cjk_char(ch) {
            if let Some(ws) = word_start.take() {
                out.push(&s[ws..i]);
            }
            out.push(&s[i..i + ch.len_utf8()]);
        } else if word_start.is_none() {
            word_start = Some(i);
        }
    }
    if let Some(ws) = word_start {
        out.push(&s[ws..]);
    }
    out
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn collapse_ws_preserve_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    let mut after_newline = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            pending_space = false;
            out.push('\n');
            after_newline = true;
        } else if ch == '\n' {
            pending_space = false;
            out.push('\n');
            after_newline = true;
        } else if ch.is_whitespace() {
            if !after_newline {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
            after_newline = false;
        }
    }
    if pending_space {
        out.push(' ');
    }
    out
}

fn normalize_ws(s: &str, ws: WhiteSpace) -> String {
    match ws {
        WhiteSpace::Pre | WhiteSpace::PreWrap => {
            if s.contains('\r') {
                s.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                s.to_string()
            }
        }
        WhiteSpace::PreLine => collapse_ws_preserve_newlines(s),
        WhiteSpace::Normal | WhiteSpace::NoWrap => collapse_ws(s),
    }
}

fn measure_max_line_width(s: &str, tst: &ComputedStyle, metrics: &dyn TextMetrics) -> f32 {
    let mut max_w = 0.0f32;
    for line in s.split('\n') {
        if !line.is_empty() {
            let (tw, _) = metrics.measure(
                line,
                tst.font_size,
                tst.font_weight,
                tst.font_italic,
                tst.font_mono,
                &tst.font_family,
            );
            max_w = max_w.max(tw);
        }
    }
    max_w
}

fn collect_select_options(doc: &Document, id: NodeId, out: &mut Vec<String>) {
    let mut stack: Vec<NodeId> = doc.nodes[id.0].children.iter().rev().copied().collect();
    while let Some(nid) = stack.pop() {
        let Some(ce) = doc.elem(nid) else {
            continue;
        };
        if ce.tag == "option" {
            out.push(doc.text_content(nid).trim().to_string());
        } else {
            for &cid in doc.nodes[nid.0].children.iter().rev() {
                stack.push(cid);
            }
        }
    }
}

pub fn max_content_width(root: &LayoutBox) -> f32 {
    fn walk(b: &LayoutBox, clip_right: Option<f32>, max_r: &mut f32) {
        if b.style.position == Position::Fixed {
            return;
        }
        let raw_r = b.rect.x + b.rect.w;
        let eff_r = match clip_right {
            Some(cr) => raw_r.min(cr),
            None => raw_r,
        };
        if eff_r > *max_r {
            *max_r = eff_r;
        }
        let next_clip = if b.style.clips_overflow() {
            Some(match clip_right {
                Some(cr) => cr.min(raw_r),
                None => raw_r,
            })
        } else {
            clip_right
        };
        for c in &b.children {
            walk(c, next_clip, max_r);
        }
    }
    let mut max_r = root.rect.x + root.rect.w;
    walk(root, None, &mut max_r);
    max_r
}

pub fn find_text_matches_ext(
    root: &LayoutBox,
    query: &str,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
) -> Vec<FindMatch> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let q_chars = q.chars().count();
    let mut out = Vec::new();
    collect_find_matches_ext(root, None, false, 0.0, 0.0, false, None, None, &q, q_chars, box_scrolls, &mut out);
    out
}

fn intersect_rect(a: RectF, b: RectF) -> RectF {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    RectF { x: x0, y: y0, w: (x1 - x0).max(0.0), h: (y1 - y0).max(0.0) }
}

#[allow(clippy::too_many_arguments)]
fn collect_find_matches_ext(
    b: &LayoutBox,
    parent_node: Option<NodeId>,
    anc_fixed: bool,
    acc_dx: f32,
    acc_dy: f32,
    has_tf_cb: bool,
    clip_rect: Option<RectF>,
    nearest_scroller: Option<(NodeId, RectF, f32, f32)>,
    q: &str,
    q_chars: usize,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
    out: &mut Vec<FindMatch>,
) {
    let is_text_run = matches!(b.kind, BoxKind::TextRun { .. });
    let (cur_fixed, cur_dx, cur_dy, cur_clip, cur_scroller) = if !is_text_run && b.style.position == Position::Fixed && !has_tf_cb {
        (true, 0.0, 0.0, None, None)
    } else {
        (anc_fixed, acc_dx, acc_dy, clip_rect, nearest_scroller)
    };
    if let BoxKind::TextRun { text, .. } = &b.kind {
        let hay = text.to_lowercase();
        let total_chars = hay.chars().count();
        if total_chars > 0 {
            let mut offset = 0;
            while let Some(rel) = hay[offset..].find(q) {
                let start = offset + rel;
                let end = start + q.len();
                let start_chars = hay[..start].chars().count();
                let x0 = b.rect.x + b.rect.w * (start_chars as f32 / total_chars as f32);
                let x1 = b.rect.x + b.rect.w * ((start_chars + q_chars) as f32 / total_chars as f32);
                let mw = (x1 - x0).max(2.0);
                let scroll_container = cur_scroller.map(|(sc_id, sc_rect, max_sx, max_sy)| {
                    let rel_x = x0 - sc_rect.x;
                    let rel_y = b.rect.y - sc_rect.y;
                    let want_sx = if max_sx > 0.0 && (rel_x < 0.0 || rel_x + mw > sc_rect.w) {
                        (rel_x - 20.0).clamp(0.0, max_sx)
                    } else {
                        0.0
                    };
                    let want_sy = if max_sy > 0.0 {
                        (rel_y - sc_rect.h * 0.35).clamp(0.0, max_sy)
                    } else {
                        0.0
                    };
                    (sc_id, want_sx, want_sy)
                });
                out.push(FindMatch {
                    rect: RectF {
                        x: x0,
                        y: b.rect.y,
                        w: mw,
                        h: b.rect.h,
                    },
                    is_fixed: cur_fixed,
                    scroll_dx: cur_dx,
                    scroll_dy: cur_dy,
                    clip_rect: cur_clip,
                    scroll_container,
                });
                offset = end;
            }
        }
    }
    let next_clip = if !is_text_run && b.style.clips_overflow() {
        let own_win = RectF {
            x: b.rect.x - cur_dx,
            y: b.rect.y - cur_dy,
            w: b.rect.w,
            h: b.rect.h,
        };
        Some(match cur_clip {
            Some(prev) => intersect_rect(prev, own_win),
            None => own_win,
        })
    } else {
        cur_clip
    };
    let next_scroller = if !is_text_run && is_scrollable_style(&b.style) {
        let max_sx = if is_scrollable_axis(b.style.overflow_x) {
            (b.scroll_content_w - b.rect.w).max(0.0)
        } else {
            0.0
        };
        let max_sy = if is_scrollable_axis(b.style.overflow_y) {
            (b.scroll_content_h - b.rect.h).max(0.0)
        } else {
            0.0
        };
        if max_sx > 1.0 || max_sy > 1.0 {
            Some((b.node, b.rect, max_sx, max_sy))
        } else {
            cur_scroller
        }
    } else {
        cur_scroller
    };
    let (own_dx, own_dy) = if !is_text_run && Some(b.node) != parent_node {
        box_scrolls.get(&b.node).copied().unwrap_or((b.scroll_x, b.scroll_y))
    } else {
        (0.0, 0.0)
    };
    let next_tf_cb = has_tf_cb || (!is_text_run && establishes_fixed_cb(&b.style));
    let next_dx = cur_dx + own_dx;
    let next_dy = cur_dy + own_dy;
    for c in &b.children {
        collect_find_matches_ext(
            c, Some(b.node), cur_fixed, next_dx, next_dy, next_tf_cb, next_clip, next_scroller, q, q_chars, box_scrolls, out,
        );
    }
}

#[cfg(test)]
pub fn find_text_matches(root: &LayoutBox, query: &str) -> Vec<RectF> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let q_chars = q.chars().count();
    let mut out = Vec::new();
    collect_find_matches(root, &q, q_chars, &mut out);
    out
}

#[cfg(test)]
fn collect_find_matches(b: &LayoutBox, q: &str, q_chars: usize, out: &mut Vec<RectF>) {
    if let BoxKind::TextRun { text, .. } = &b.kind {
        let hay = text.to_lowercase();
        let total_chars = hay.chars().count();
        if total_chars > 0 {
            let mut offset = 0;
            while let Some(rel) = hay[offset..].find(q) {
                let start = offset + rel;
                let end = start + q.len();
                let start_chars = hay[..start].chars().count();
                let x0 = b.rect.x + b.rect.w * (start_chars as f32 / total_chars as f32);
                let x1 = b.rect.x + b.rect.w * ((start_chars + q_chars) as f32 / total_chars as f32);
                out.push(RectF {
                    x: x0,
                    y: b.rect.y,
                    w: (x1 - x0).max(2.0),
                    h: b.rect.h,
                });
                offset = end;
            }
        }
    }
    for c in &b.children {
        collect_find_matches(c, q, q_chars, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_stacking_path<'a>(
    sc: &'a LayoutBox,
    path: &[usize],
    vx: f32,
    vy: f32,
    child_sx: f32,
    child_sy: f32,
    sticky_off: f32,
    scrollport_top: f32,
    has_transform_cb: bool,
) -> Option<(&'a LayoutBox, f32, f32, f32, f32, bool)> {
    let mut cur = sc;
    let mut sx = child_sx;
    let mut sy = child_sy;
    let mut st = sticky_off;
    let mut sp_top = scrollport_top;
    let mut tf_cb = has_transform_cb;
    for &idx in &path[..path.len().saturating_sub(1)] {
        let anc = cur.children.get(idx)?;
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
            if !sr.contains(vx, vy) {
                return None;
            }
        }
        tf_cb = tf_cb || establishes_fixed_cb(&anc.style);
        sx = eff_sx + anc.scroll_x;
        sy = eff_sy + anc.scroll_y;
        st = next_st;
        sp_top = if is_scrollable_style(&anc.style) { anc.rect.y + anc.scroll_y } else { cur_sp_top };
        cur = anc;
    }
    let last = *path.last()?;
    let target = cur.children.get(last)?;
    Some((target, sx, sy, st, sp_top, tf_cb))
}

pub fn find_scrollable_at(
    root: &LayoutBox,
    vx: f32,
    vy: f32,
    scroll_x: f32,
    scroll_y: f32,
    vh: f32,
) -> Option<(NodeId, f32, f32, f32, f32)> {
    find_scrollable_inner(root, vx, vy, scroll_x, scroll_y, 0.0, scroll_y, vh, true, false)
}

#[allow(clippy::too_many_arguments)]
fn find_scrollable_inner(
    root: &LayoutBox,
    vx: f32,
    vy: f32,
    scroll_x: f32,
    scroll_y: f32,
    sticky_off: f32,
    scrollport_top: f32,
    vh: f32,
    as_sc: bool,
    has_transform_cb: bool,
) -> Option<(NodeId, f32, f32, f32, f32)> {
    let (eff_sx, eff_sy, next_sticky, cur_sp_top) = if root.style.position == Position::Fixed && !has_transform_cb {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (scroll_x, scroll_y, sticky_off + sticky_delta_in_port(root, scrollport_top), scrollport_top)
    };
    let screen_rect = RectF {
        x: root.rect.x - eff_sx,
        y: root.rect.y - eff_sy + next_sticky,
        w: root.rect.w,
        h: root.rect.h,
    };
    let (lx, ly) = if !root.style.transform().is_empty() {
        let inv = Mat2D::for_box(screen_rect, &root.style).invert()?;
        inv.apply(vx, vy)
    } else {
        (vx, vy)
    };
    if root.style.clips_overflow() && !screen_rect.contains(lx, ly) {
        return None;
    }

    let next_tf_cb = has_transform_cb || establishes_fixed_cb(&root.style);
    let child_sx = eff_sx + root.scroll_x;
    let child_sy = eff_sy + root.scroll_y;
    let child_sp_top = if is_scrollable_style(&root.style) { root.rect.y + root.scroll_y } else { cur_sp_top };
    if as_sc {
        let layers = collect_stacking_layers(root);
        for path in layers.pos.iter().rev() {
            if let Some((target, psx, psy, pst, psp, ptf)) =
                resolve_stacking_path(root, path, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, next_tf_cb)
            {
                if let Some(hit) = find_scrollable_inner(
                    target, lx, ly, psx, psy, pst, psp, vh, target.style.is_stacking_context(), ptf,
                ) {
                    return Some(hit);
                }
            }
        }
        for path in layers.zero.iter().rev() {
            if let Some((target, psx, psy, pst, psp, ptf)) =
                resolve_stacking_path(root, path, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, next_tf_cb)
            {
                if let Some(hit) = find_scrollable_inner(
                    target, lx, ly, psx, psy, pst, psp, vh, target.style.is_stacking_context(), ptf,
                ) {
                    return Some(hit);
                }
            }
        }
        for ch in root.children.iter().rev() {
            if is_promoted_child(ch) {
                continue;
            }
            if let Some(hit) = find_scrollable_inner(ch, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, vh, false, next_tf_cb) {
                return Some(hit);
            }
        }
        for path in layers.neg.iter().rev() {
            if let Some((target, psx, psy, pst, psp, ptf)) =
                resolve_stacking_path(root, path, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, next_tf_cb)
            {
                if let Some(hit) = find_scrollable_inner(
                    target, lx, ly, psx, psy, pst, psp, vh, target.style.is_stacking_context(), ptf,
                ) {
                    return Some(hit);
                }
            }
        }
    } else {
        for ch in root.children.iter().rev() {
            if is_promoted_child(ch) {
                continue;
            }
            if let Some(hit) = find_scrollable_inner(ch, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, vh, false, next_tf_cb) {
                return Some(hit);
            }
        }
    }

    let max_sx = if is_scrollable_axis(root.style.overflow_x) && root.scroll_content_w > root.rect.w + 1.0 {
        (root.scroll_content_w - root.rect.w).max(0.0)
    } else {
        0.0
    };
    let max_sy = if is_scrollable_axis(root.style.overflow_y) && root.scroll_content_h > root.rect.h + 1.0 {
        (root.scroll_content_h - root.rect.h).max(0.0)
    } else {
        0.0
    };
    if (max_sx > 0.0 || max_sy > 0.0) && screen_rect.contains(lx, ly) {
        return Some((root.node, max_sx, max_sy, root.scroll_x, root.scroll_y));
    }
    None
}

#[cfg(test)]
pub fn collect_media_boxes(
    root: &LayoutBox,
    out: &mut Vec<(NodeId, String, bool, RectF, f32, f32)>,
) {
    fn walk(
        b: &LayoutBox,
        acc_sx: f32,
        acc_sy: f32,
        has_tf_cb: bool,
        out: &mut Vec<(NodeId, String, bool, RectF, f32, f32)>,
    ) {
        let (eff_sx, eff_sy) = if b.style.position == Position::Fixed && !has_tf_cb {
            (0.0, 0.0)
        } else {
            (acc_sx, acc_sy)
        };
        match &b.kind {
            BoxKind::Video { node, src, .. } => {
                out.push((*node, src.clone(), true, b.rect, eff_sx, eff_sy));
            }
            BoxKind::Audio { node, src } => {
                out.push((*node, src.clone(), false, b.rect, eff_sx, eff_sy));
            }
            _ => {}
        }
        let next_tf_cb = has_tf_cb || establishes_fixed_cb(&b.style);
        let next_sx = eff_sx + b.scroll_x;
        let next_sy = eff_sy + b.scroll_y;
        for c in &b.children {
            walk(c, next_sx, next_sy, next_tf_cb, out);
        }
    }
    walk(root, 0.0, 0.0, false, out);
}

pub fn hit_test(root: &LayoutBox, vx: f32, vy: f32, scroll_x: f32, scroll_y: f32, vh: f32) -> Option<HitInfo> {
    hit_test_inner(root, vx, vy, scroll_x, scroll_y, 0.0, scroll_y, vh, true, false)
}

#[allow(clippy::too_many_arguments)]
fn hit_test_inner(
    root: &LayoutBox,
    vx: f32,
    vy: f32,
    scroll_x: f32,
    scroll_y: f32,
    sticky_off: f32,
    scrollport_top: f32,
    vh: f32,
    as_sc: bool,
    has_transform_cb: bool,
) -> Option<HitInfo> {
    let (eff_sx, eff_sy, next_sticky, cur_sp_top) = if root.style.position == Position::Fixed && !has_transform_cb {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (scroll_x, scroll_y, sticky_off + sticky_delta_in_port(root, scrollport_top), scrollport_top)
    };
    let screen_rect = RectF {
        x: root.rect.x - eff_sx,
        y: root.rect.y - eff_sy + next_sticky,
        w: root.rect.w,
        h: root.rect.h,
    };

    let (lx, ly) = if !root.style.transform().is_empty() {
        let inv = Mat2D::for_box(screen_rect, &root.style).invert()?;
        inv.apply(vx, vy)
    } else {
        (vx, vy)
    };

    if root.style.clips_overflow() && !screen_rect.contains(lx, ly) {
        return None;
    }

    let next_tf_cb = has_transform_cb || establishes_fixed_cb(&root.style);
    let child_sx = eff_sx + root.scroll_x;
    let child_sy = eff_sy + root.scroll_y;
    let child_sp_top = if is_scrollable_style(&root.style) { root.rect.y + root.scroll_y } else { cur_sp_top };
    if as_sc {
        let layers = collect_stacking_layers(root);
        for path in layers.pos.iter().rev() {
            if let Some((target, psx, psy, pst, psp, ptf)) =
                resolve_stacking_path(root, path, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, next_tf_cb)
            {
                if let Some(h) = hit_test_inner(
                    target, lx, ly, psx, psy, pst, psp, vh, target.style.is_stacking_context(), ptf,
                ) {
                    return Some(h);
                }
            }
        }
        for path in layers.zero.iter().rev() {
            if let Some((target, psx, psy, pst, psp, ptf)) =
                resolve_stacking_path(root, path, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, next_tf_cb)
            {
                if let Some(h) = hit_test_inner(
                    target, lx, ly, psx, psy, pst, psp, vh, target.style.is_stacking_context(), ptf,
                ) {
                    return Some(h);
                }
            }
        }
        for ch in root.children.iter().rev() {
            if is_promoted_child(ch) {
                continue;
            }
            if let Some(h) = hit_test_inner(ch, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, vh, false, next_tf_cb) {
                return Some(h);
            }
        }
        for path in layers.neg.iter().rev() {
            if let Some((target, psx, psy, pst, psp, ptf)) =
                resolve_stacking_path(root, path, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, next_tf_cb)
            {
                if let Some(h) = hit_test_inner(
                    target, lx, ly, psx, psy, pst, psp, vh, target.style.is_stacking_context(), ptf,
                ) {
                    return Some(h);
                }
            }
        }
    } else {
        for ch in root.children.iter().rev() {
            if is_promoted_child(ch) {
                continue;
            }
            if let Some(h) = hit_test_inner(ch, lx, ly, child_sx, child_sy, next_sticky, child_sp_top, vh, false, next_tf_cb) {
                return Some(h);
            }
        }
    }

    if !screen_rect.contains(lx, ly) {
        return None;
    }
    match &root.kind {
        BoxKind::TextRun { link_href, link_node, .. } => Some(HitInfo {
            node: root.node,
            link_href: link_href.clone(),
            link_node: *link_node,
            image_src: None,
            cursor: if link_href.is_some() || root.style.cursor == CursorKind::Pointer {
                CursorKind::Pointer
            } else {
                CursorKind::Text
            },
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Image { src, link_href, link_node, .. } => Some(HitInfo {
            node: root.node,
            link_href: link_href.clone(),
            link_node: *link_node,
            image_src: Some(src.clone()),
            cursor: if link_href.is_some() { CursorKind::Pointer } else { root.style.cursor },
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Video { node, .. } | BoxKind::Audio { node, .. } => Some(HitInfo {
            node: *node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: CursorKind::Pointer,
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Svg { link_href, link_node, .. } => Some(HitInfo {
            node: root.node,
            link_href: link_href.clone(),
            link_node: *link_node,
            image_src: None,
            cursor: if link_href.is_some() { CursorKind::Pointer } else { root.style.cursor },
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Canvas { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: root.style.cursor,
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Input { input_kind, .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: if *input_kind == 0 { CursorKind::Text } else { CursorKind::Pointer },
            box_rect: screen_rect,
            is_input: true,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Button { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: CursorKind::Pointer,
            box_rect: screen_rect,
            is_input: false,
            is_button: true,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Checkbox { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: CursorKind::Pointer,
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: true,
            is_select: false,
        }),
        BoxKind::Select { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: CursorKind::Pointer,
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: true,
        }),
        _ => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            image_src: None,
            cursor: root.style.cursor,
            box_rect: screen_rect,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
    }
}

#[cfg(test)]
pub fn extract_selected_text_2d(
    root: &LayoutBox,
    sel: TextSel,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
) -> String {
    extract_selected_text_2d_scrolled(root, sel, 0.0, 0.0, box_scrolls)
}

pub fn extract_selected_text_2d_scrolled(
    root: &LayoutBox,
    sel: TextSel,
    scroll_x: f32,
    scroll_y: f32,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
) -> String {
    let sel_screen = TextSel {
        x0: sel.x0 - scroll_x,
        y0: sel.y0 - scroll_y,
        x1: sel.x1 - scroll_x,
        y1: sel.y1 - scroll_y,
    }
    .normalized();
    let mut out = String::new();
    let mut prev: Option<(f32, f32, f32)> = None;
    collect_selected_2d(
        root, None, scroll_x, scroll_y, 0.0, scroll_y, false, None, sel_screen, box_scrolls, &mut prev, &mut out,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_selected_2d(
    b: &LayoutBox,
    parent_node: Option<NodeId>,
    acc_sx: f32,
    acc_sy: f32,
    sticky_off: f32,
    scrollport_top: f32,
    has_tf_cb: bool,
    clip: Option<RectF>,
    sel_screen: TextSel,
    box_scrolls: &HashMap<NodeId, (f32, f32)>,
    prev: &mut Option<(f32, f32, f32)>,
    out: &mut String,
) {
    let is_text_run = matches!(b.kind, BoxKind::TextRun { .. });
    let (eff_sx, eff_sy, next_sticky, cur_sp_top, cur_clip) = if !is_text_run && b.style.position == Position::Fixed && !has_tf_cb {
        (0.0, 0.0, 0.0, 0.0, None)
    } else {
        let sd = if is_text_run { 0.0 } else { sticky_delta_in_port(b, scrollport_top) };
        (acc_sx, acc_sy, sticky_off + sd, scrollport_top, clip)
    };
    let vis = RectF {
        x: b.rect.x - eff_sx,
        y: b.rect.y - eff_sy + next_sticky,
        w: b.rect.w,
        h: b.rect.h,
    };
    if let BoxKind::TextRun { text, .. } = &b.kind {
        let clipped_out = cur_clip.is_some_and(|cr| {
            vis.x + vis.w <= cr.x
                || vis.x >= cr.x + cr.w
                || vis.y + vis.h <= cr.y
                || vis.y >= cr.y + cr.h
        });
        if !clipped_out && !text.is_empty() {
            if let Some((lx, rx)) = text_run_sel_span(vis, sel_screen) {
                let n = text.chars().count();
                if n > 0 && vis.w > 0.0 {
                    let c0 = (((lx - vis.x) / vis.w).clamp(0.0, 1.0) * n as f32)
                        .round()
                        .clamp(0.0, n as f32) as usize;
                    let c1 = (((rx - vis.x) / vis.w).clamp(0.0, 1.0) * n as f32)
                        .round()
                        .clamp(0.0, n as f32) as usize;
                    if c1 > c0 {
                        let b0 = text.char_indices().nth(c0).map_or(text.len(), |(i, _)| i);
                        let b1 = text.char_indices().nth(c1).map_or(text.len(), |(i, _)| i);
                        let slice = &text[b0..b1];
                        let mid_y = vis.y + vis.h * 0.5;
                        if let Some((prev_mid, prev_h, prev_right)) = *prev {
                            let line_thresh = (prev_h.min(vis.h) * 0.5).max(4.0);
                            if (mid_y - prev_mid).abs() > line_thresh {
                                while out.ends_with(' ') {
                                    out.pop();
                                }
                                if !out.is_empty() && !out.ends_with('\n') {
                                    out.push('\n');
                                }
                            } else if vis.x > prev_right + 1.0
                                && !out.is_empty()
                                && !out.ends_with(char::is_whitespace)
                                && !slice.starts_with(char::is_whitespace)
                            {
                                out.push(' ');
                            }
                        }
                        out.push_str(slice);
                        *prev = Some((mid_y, vis.h, vis.x + vis.w));
                    }
                }
            }
        }
        return;
    }

    let next_clip = if b.style.clips_overflow() {
        Some(match cur_clip {
            Some(cr) => intersect_rect(cr, vis),
            None => vis,
        })
    } else {
        cur_clip
    };

    let (own_dx, own_dy) = if Some(b.node) != parent_node {
        box_scrolls.get(&b.node).copied().unwrap_or((b.scroll_x, b.scroll_y))
    } else {
        (0.0, 0.0)
    };
    let next_tf_cb = has_tf_cb || establishes_fixed_cb(&b.style);
    let next_sx = eff_sx + own_dx;
    let next_sy = eff_sy + own_dy;
    let next_sp_top = if is_scrollable_style(&b.style) {
        b.rect.y + own_dy
    } else {
        cur_sp_top
    };
    for c in &b.children {
        collect_selected_2d(
            c, Some(b.node), next_sx, next_sy, next_sticky, next_sp_top, next_tf_cb, next_clip, sel_screen, box_scrolls, prev, out,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::{css, html};

    struct FixedMetrics;
    impl TextMetrics for FixedMetrics {
        fn measure(&self, text: &str, font_px: f32, _w: u16, _i: bool, _m: bool, _f: &[String]) -> (f32, f32) {
            (text.chars().count() as f32 * font_px * 0.55, font_px * 1.2)
        }
    }

    #[test]
    fn block_centering_wrapping_and_flex_row() {
        let doc = html::parse_html(
            r#"<html><body>
            <div id="card" style="width: 400px; margin: 20px auto; padding: 16px;">
              <p>Hello world <a href="https://example.com">link</a></p>
              <div style="display: flex; gap: 10px;">
                <div>Left</div><div>Right</div>
              </div>
            </div></body></html>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 800.0, None, None);
        let (root, total_h) = build_layout(&doc, &styles, 1000.0, 800.0, 1.0, None, &FixedMetrics, &HashMap::new());
        assert!(total_h > 60.0);
        let card_id = doc.get_element_by_id("card").unwrap();
        let card = root.children.iter().find(|b| b.node == card_id).unwrap();
        assert!((card.rect.x - 284.0).abs() < 2.0);
        let hit = hit_test(&root, card.rect.x + 120.0, card.rect.y + 30.0, 0.0, 0.0, 800.0);
        assert!(hit.is_some());
    }

    #[test]
    fn grid_positioning_zindex_clip_and_transform_hit_test() {
        let doc = html::parse_html(
            r#"<body style="margin:0;">
            <div id="g" style="display:grid; grid-template-columns: repeat(3, 1fr); gap: 10px; width: 320px;">
              <div id="c1" style="height: 20px;">A</div>
              <div id="c2" style="grid-column: span 2; height: 20px;">B</div>
            </div>
            <div id="back" style="position:absolute; left:0px; top:100px; width:100px; height:100px; z-index:1;"></div>
            <div id="front" style="position:absolute; left:0px; top:100px; width:100px; height:100px; z-index:10;"></div>
            <div id="fx" style="position:fixed; left:0px; top:0px; width:50px; height:50px;"></div>
            <div id="clip" style="overflow:hidden; width:50px; height:50px;">
              <div id="out" style="width:200px; height:20px;"></div>
            </div>
            <div id="mv" style="position:absolute; left:100px; top:300px; width:40px; height:40px; transform: translate(50px, 0px);"></div>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());

        let g = root.children.iter().find(|b| b.node == doc.get_element_by_id("g").unwrap()).unwrap();
        assert_eq!(g.children.len(), 2);
        assert!((g.children[0].rect.w - 100.0).abs() < 1.0);
        assert!((g.children[1].rect.w - 210.0).abs() < 1.0);

        let front_id = doc.get_element_by_id("front").unwrap();
        assert_eq!(hit_test(&root, 10.0, 110.0, 0.0, 0.0, 600.0).unwrap().node, front_id);

        let fx_id = doc.get_element_by_id("fx").unwrap();
        assert_eq!(hit_test(&root, 10.0, 10.0, 0.0, 500.0, 600.0).unwrap().node, fx_id);

        let clip = root.children.iter().find(|b| b.node == doc.get_element_by_id("clip").unwrap()).unwrap();
        assert_ne!(
            hit_test(&root, clip.rect.x + 120.0, clip.rect.y + 5.0, 0.0, 0.0, 600.0).map(|h| h.node),
            doc.get_element_by_id("out")
        );

        let mv_id = doc.get_element_by_id("mv").unwrap();
        assert_eq!(hit_test(&root, 160.0, 310.0, 0.0, 0.0, 600.0).unwrap().node, mv_id);
    }

    #[test]
    fn flex_grid_height_nowrap_img_and_sticky_fixes() {
        let doc = html::parse_html(
            r#"<body style="margin:0;">
            <div id="fx" style="display:flex; width:500px; gap:10px;">
              <div id="f1" style="width:100px; height:20px;"></div>
              <div id="f2" style="width:0px; flex-grow:1; height:20px;"></div>
              <div id="f3" style="width:0px; flex-grow:2; height:20px;"></div>
            </div>
            <div id="fxp" style="display:flex; width:400px;">
              <div id="fp" style="width:50%; height:20px;"></div>
            </div>
            <div id="fxc" style="display:flex; flex-direction:column; width:200px; height:200px; gap:10px;">
              <div id="fc1" style="height:40px;"></div>
              <div id="fc2" style="height:0px; flex-grow:1;"></div>
            </div>
            <div id="ftxt" style="display:flex; width:300px;">Direct text</div>
            <div id="g" style="display:grid; grid-template-columns: repeat(3, 1fr); gap:10px; width:320px;">
              <div id="span_all" style="grid-column: 1 / -1; height:20px;"></div>
            </div>
            <div id="gmm" style="display:grid; grid-template-columns: minmax(200px, 1fr) 1fr 1fr; width:400px;">
              <div id="m1" style="height:10px;"></div>
              <div id="m2" style="height:10px;"></div>
              <div id="m3" style="height:10px;"></div>
            </div>
            <div id="gaf" style="display:grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap:10px; width:500px;">
              <div id="a1" style="height:10px;"></div>
              <div id="a2" style="height:10px;"></div>
            </div>
            <div id="cliph" style="height:30px;">
              <div style="height:120px;"></div>
            </div>
            <div id="nw" style="width:40px; white-space:nowrap;">Hello world again</div>
            <img id="pic" src="https://example.com/a.png" style="display:block; width:200px;">
            <div id="sec" style="height:500px;">
              <div id="stk" style="position:sticky; top:10px; height:40px;"></div>
            </div>
            <div id="ra" style="width:100px; height:20px; margin-left:auto;"></div>
            <div id="t1" style="height:50px; margin-bottom:20px;"></div>
            <div id="t2" style="height:50px; margin-top:-10px;"></div>
            <table id="tbl"><tr><td><table id="inner"><tr><td>In</td></tr></table></td></tr></table>
            </body>"#,
        );
        let mut img_sizes = HashMap::new();
        img_sizes.insert("https://example.com/a.png".to_string(), (400, 200));
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &img_sizes);
        let find = |id: &str| root.children.iter().find(|b| b.node == doc.get_element_by_id(id).unwrap()).unwrap();

        let fx = find("fx");
        assert!((fx.children[0].rect.w - 100.0).abs() < 1.0);
        assert!((fx.children[1].rect.w - 126.67).abs() < 1.0);
        assert!((fx.children[2].rect.w - 253.33).abs() < 1.0);

        let fxp = find("fxp");
        assert!((fxp.children[0].rect.w - 200.0).abs() < 1.0);

        let fxc = find("fxc");
        assert!((fxc.children[0].rect.h - 40.0).abs() < 1.0);
        assert!((fxc.children[1].rect.h - 150.0).abs() < 1.0);

        let ftxt = find("ftxt");
        assert_eq!(ftxt.children.len(), 1);
        assert!(matches!(&ftxt.children[0].kind, BoxKind::TextRun { text, .. } if text == "Direct text"));

        let g = find("g");
        assert!((g.children[0].rect.w - 320.0).abs() < 1.0);

        let gmm = find("gmm");
        assert!((gmm.children[0].rect.w - 200.0).abs() < 1.0);
        assert!((gmm.children[1].rect.w - 100.0).abs() < 1.0);
        assert!((gmm.children[2].rect.w - 100.0).abs() < 1.0);

        let gaf = find("gaf");
        assert!((gaf.children[0].rect.w - 245.0).abs() < 1.0);
        assert!((gaf.children[1].rect.w - 245.0).abs() < 1.0);

        assert!((find("cliph").rect.h - 30.0).abs() < 0.5);
        assert_eq!(find("nw").children.len(), 1);

        let pic = find("pic");
        assert!((pic.rect.w - 200.0).abs() < 0.5);
        assert!((pic.rect.h - 100.0).abs() < 0.5);

        let sec = find("sec");
        let stk = &sec.children[0];
        assert!((stk.sticky_bounds.unwrap().h - 500.0).abs() < 0.5);

        let ra = find("ra");
        assert!((ra.rect.x - 900.0).abs() < 0.5);

        let t1 = find("t1");
        let t2 = find("t2");
        assert!((t2.rect.y - (t1.rect.y + t1.rect.h + 10.0)).abs() < 0.5);

        let tbl = find("tbl");
        assert_eq!(tbl.children.len(), 1);
    }

    #[test]
    fn p2_textarea_select_find_and_horizontal_extent() {
        let mut doc = html::parse_html(
            r#"<body style="margin:0;">
            <div>
              <input id="inp" type="text">
              <textarea id="ta"></textarea>
              <select id="sel1"><option value="a">Alpha</option><option value="b" selected>Beta</option></select>
              <select id="sel2"><option value="x">Xray</option><option value="y">Yankee</option></select>
              <select id="sel3"><option value="m">Mike</option><option value="n" selected>November</option></select>
            </div>
            <p id="para">Hello Rust hello</p>
            <div id="wide" style="width:1400px; height:20px;"></div>
            <div id="fxw" style="position:fixed; left:1800px; top:0px; width:200px; height:20px;"></div>
            <div id="clipw" style="width:100px; height:20px; overflow:hidden;">
              <div style="width:1600px; height:10px;"></div>
            </div>
            </body>"#,
        );
        let sel3_id = doc.get_element_by_id("sel3").unwrap();
        doc.elem_mut(sel3_id).unwrap().value = "m".into();

        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());

        fn find_node<'a>(b: &'a LayoutBox, id: NodeId) -> Option<&'a LayoutBox> {
            if b.node == id {
                return Some(b);
            }
            for c in &b.children {
                if let Some(found) = find_node(c, id) {
                    return Some(found);
                }
            }
            None
        }

        let inp = find_node(&root, doc.get_element_by_id("inp").unwrap()).unwrap();
        assert!(matches!(inp.kind, BoxKind::Input { multiline: false, .. }));

        let ta = find_node(&root, doc.get_element_by_id("ta").unwrap()).unwrap();
        assert!(matches!(ta.kind, BoxKind::Input { multiline: true, .. }));

        let sel1 = find_node(&root, doc.get_element_by_id("sel1").unwrap()).unwrap();
        assert!(matches!(&sel1.kind, BoxKind::Select { selected_label } if selected_label == "Beta"));
        let sel1_hit = hit_test(&root, sel1.rect.x + 8.0, sel1.rect.y + 8.0, 0.0, 0.0, 600.0).unwrap();
        assert!(sel1_hit.is_select);
        assert_eq!(sel1_hit.node, sel1.node);

        let sel2 = find_node(&root, doc.get_element_by_id("sel2").unwrap()).unwrap();
        assert!(matches!(&sel2.kind, BoxKind::Select { selected_label } if selected_label == "Xray"));

        let sel3 = find_node(&root, sel3_id).unwrap();
        assert!(matches!(&sel3.kind, BoxKind::Select { selected_label } if selected_label == "Mike"));

        assert!(find_text_matches(&root, "   ").is_empty());
        let matches = find_text_matches(&root, "HELLO");
        assert_eq!(matches.len(), 2);
        assert!(matches[1].x > matches[0].x);
        assert!(matches[0].w > 0.0 && matches[0].h > 0.0);

        let full_run = find_text_matches(&root, "Rust");
        assert_eq!(full_run.len(), 1);
        assert!(full_run[0].w > 0.0);

        let max_w = max_content_width(&root);
        assert!((max_w - 1400.0).abs() < 1.0);

        let wide_id = doc.get_element_by_id("wide").unwrap();
        let wide = find_node(&root, wide_id).unwrap();
        assert_eq!(
            hit_test(&root, 950.0, wide.rect.y + 5.0, 400.0, 0.0, 600.0).unwrap().node,
            wide_id
        );
    }

    #[test]
    fn flex_shrink_basis_and_order() {
        let doc = html::parse_html(
            r#"<body style="margin:0;">
            <div id="row" style="display:flex; width:300px;">
              <div id="a" style="flex-basis:200px; flex-shrink:1; order:2; height:20px;"></div>
              <div id="b" style="flex-basis:200px; flex-shrink:3; order:1; height:20px;"></div>
            </div>
            <div id="noshrink" style="display:flex; width:300px;">
              <div id="ns1" style="flex-basis:200px; flex-shrink:0; height:20px;"></div>
              <div id="ns2" style="flex-basis:200px; flex-shrink:1; height:20px;"></div>
            </div>
            <div id="col" style="display:flex; flex-direction:column; width:100px; height:100px;">
              <div id="c1" style="flex-basis:100px; flex-shrink:1;"></div>
              <div id="c2" style="flex-basis:100px; flex-shrink:1;"></div>
            </div>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());
        let find = |id: &str| root.children.iter().find(|b| b.node == doc.get_element_by_id(id).unwrap()).unwrap();

        let row = find("row");
        assert_eq!(row.children[0].node, doc.get_element_by_id("b").unwrap());
        assert_eq!(row.children[1].node, doc.get_element_by_id("a").unwrap());
        assert!((row.children[0].rect.w - 125.0).abs() < 1.0);
        assert!((row.children[1].rect.w - 175.0).abs() < 1.0);

        let ns = find("noshrink");
        assert!((ns.children[0].rect.w - 200.0).abs() < 1.0);
        assert!((ns.children[1].rect.w - 100.0).abs() < 1.0);

        let col = find("col");
        assert!((col.children[0].rect.h - 50.0).abs() < 1.0);
        assert!((col.children[1].rect.h - 50.0).abs() < 1.0);
    }

    #[test]
    fn table_colspan_and_rowspan() {
        let doc = html::parse_html(
            r#"<body style="margin:0;">
            <table id="t" style="width:300px;">
              <tr>
                <td id="r1c1" rowspan="2" style="height:20px;">A</td>
                <td id="r1c2" colspan="2" style="height:30px;">B</td>
              </tr>
              <tr>
                <td id="r2c2" style="height:40px;">C</td>
                <td id="r2c3" style="height:20px;">D</td>
              </tr>
            </table>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());
        let t = &root.children[0];
        let by_id = |id: &str| t.children.iter().find(|b| b.node == doc.get_element_by_id(id).unwrap()).unwrap();

        let r1c1 = by_id("r1c1");
        let r1c2 = by_id("r1c2");
        let r2c2 = by_id("r2c2");
        let r2c3 = by_id("r2c3");
        assert!((r1c1.rect.w - 100.0).abs() < 1.0);
        assert!((r1c2.rect.w - 200.0).abs() < 1.0);
        assert!((r1c2.rect.x - 100.0).abs() < 1.0);
        assert!((r2c2.rect.x - 100.0).abs() < 1.0);
        assert!((r2c3.rect.x - 200.0).abs() < 1.0);
        assert!((r1c1.rect.h - (r1c2.rect.h + r2c2.rect.h)).abs() < 1.0);
        assert!((r2c2.rect.y - (r1c2.rect.y + r1c2.rect.h)).abs() < 1.0);
    }

    #[test]
    fn cjk_split_words_and_long_url_wrapping() {
        assert_eq!(split_words("Hello世界World"), vec!["Hello", "世", "界", "World"]);
        let doc = html::parse_html(
            r#"<body style="margin:0;">
            <p id="cjk" style="width:70px;">你好世界测试文字</p>
            <p id="url" style="width:120px;">https://example.com/very/long/unbroken/path/segment</p>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());
        let cjk = root.children.iter().find(|b| b.node == doc.get_element_by_id("cjk").unwrap()).unwrap();
        assert!(cjk.children.iter().any(|c| c.rect.y > cjk.children[0].rect.y + 1.0));
        let url = root.children.iter().find(|b| b.node == doc.get_element_by_id("url").unwrap()).unwrap();
        assert!(url.children.len() > 1);
        assert!(url.children.iter().any(|c| c.rect.y > url.children[0].rect.y + 1.0));
    }

    #[test]
    fn pseudo_before_after_boxes() {
        let doc = html::parse_html(r#"<body style="margin:0;"><div id="host">Body</div></body>"#);
        let sheet = css::parse_css(
            r#"#host::before { content: "[PRE]"; } #host::after { content: "[POST]"; display: block; }"#,
        );
        let styles = css::compute_styles(&doc, &[sheet.clone()], false, 1000.0, 600.0, None, None);
        let pseudos = css::compute_pseudo_styles(&doc, &[sheet], false, 1000.0, 600.0, None, None, &styles);
        let (root, _) = build_layout_ext(
            &doc,
            &styles,
            1000.0,
            600.0,
            1.0,
            None,
            &FixedMetrics,
            &HashMap::new(),
            &HashMap::new(),
            Some(&pseudos),
        );
        let host = &root.children[0];
        let mut texts = Vec::new();
        fn gather(b: &LayoutBox, out: &mut Vec<String>) {
            if let BoxKind::TextRun { text, .. } = &b.kind {
                out.push(text.clone());
            }
            for c in &b.children {
                gather(c, out);
            }
        }
        gather(host, &mut texts);
        assert_eq!(texts.first().map(String::as_str), Some("[PRE]"));
        assert_eq!(texts.last().map(String::as_str), Some("[POST]"));
    }

    #[test]
    fn inner_overflow_scroll_and_hit_test() {
        let doc = html::parse_html(
            r#"<body style="margin:0;">
            <div id="sc" style="width:200px; height:100px; overflow-y:auto;">
              <div id="top" style="width:200px; height:120px;"></div>
              <div id="bot" style="width:200px; height:120px;"></div>
            </div>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let sc_id = doc.get_element_by_id("sc").unwrap();
        let bot_id = doc.get_element_by_id("bot").unwrap();
        let mut scrolls = HashMap::new();
        scrolls.insert(sc_id, (0.0, 100.0));
        let (root, _) = build_layout_ext(
            &doc,
            &styles,
            1000.0,
            600.0,
            1.0,
            None,
            &FixedMetrics,
            &HashMap::new(),
            &scrolls,
            None,
        );
        let found = find_scrollable_at(&root, 50.0, 50.0, 0.0, 0.0, 600.0).unwrap();
        assert_eq!(found.0, sc_id);
        assert!((found.2 - 140.0).abs() < 1.0);
        assert!((found.4 - 100.0).abs() < 1.0);
        let hit = hit_test(&root, 50.0, 50.0, 0.0, 0.0, 600.0).unwrap();
        assert_eq!(hit.node, bot_id);
    }

    #[test]
    fn zindex_stacking_across_non_stacking_wrappers() {
        let doc = html::parse_html(
            r#"<body style="margin:0;">
            <div id="wrap1">
              <div id="high" style="position:absolute; left:0px; top:0px; width:100px; height:100px; z-index:10;"></div>
            </div>
            <div id="wrap2">
              <div id="low" style="position:absolute; left:0px; top:0px; width:100px; height:100px; z-index:1;"></div>
            </div>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());
        let high_id = doc.get_element_by_id("high").unwrap();
        assert_eq!(hit_test(&root, 20.0, 20.0, 0.0, 0.0, 600.0).unwrap().node, high_id);
        let layers = collect_stacking_layers(&root);
        assert_eq!(layers.pos.len(), 2);
        assert_eq!(layers.pos[0], vec![1, 0]);
        assert_eq!(layers.pos[1], vec![0, 0]);
    }

    #[test]
    fn svg_video_audio_canvas_and_calc_layout() {
        let mut doc = html::parse_html(
            r#"<body style="margin:0;">
            <svg id="ic" viewBox="0 0 32 16" style="display:block; width:64px;"><rect width="32" height="16"/></svg>
            <video id="vid" poster="p.jpg" style="display:block;"><source src="movie.mp4"></video>
            <audio id="aud" src="song.mp3" style="display:block;"></audio>
            <canvas id="cv" style="display:block;"></canvas>
            <div id="cx" style="width:calc(100% - 40px); height:20px;"></div>
            </body>"#,
        );
        let cv_id = doc.get_element_by_id("cv").unwrap();
        doc.canvases.insert(cv_id, crate::web::dom::CanvasBuffer::new(240, 120));
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());
        let find = |id: &str| root.children.iter().find(|b| b.node == doc.get_element_by_id(id).unwrap()).unwrap();

        let ic = find("ic");
        assert!(matches!(&ic.kind, BoxKind::Svg { xml, .. } if xml.contains("<svg")));
        assert!((ic.rect.w - 64.0).abs() < 0.5);
        assert!((ic.rect.h - 32.0).abs() < 0.5);

        let vid = find("vid");
        assert!(matches!(&vid.kind, BoxKind::Video { src, poster, controls, .. } if src == "movie.mp4" && poster.as_deref() == Some("p.jpg") && !controls));
        assert!((vid.rect.w - 300.0).abs() < 0.5);
        assert!((vid.rect.h - 150.0).abs() < 0.5);

        let aud = find("aud");
        assert!(matches!(&aud.kind, BoxKind::Audio { src, .. } if src == "song.mp3"));
        assert!((aud.rect.w - 300.0).abs() < 0.5);
        assert!((aud.rect.h - 40.0).abs() < 0.5);

        let cv = find("cv");
        assert!(matches!(&cv.kind, BoxKind::Canvas { node } if *node == cv_id));
        assert!((cv.rect.w - 240.0).abs() < 0.5);
        assert!((cv.rect.h - 120.0).abs() < 0.5);

        let cx = find("cx");
        assert!((cx.rect.w - 960.0).abs() < 1.0);

        let mut media = Vec::new();
        collect_media_boxes(&root, &mut media);
        assert_eq!(media.len(), 2);
        assert!(media[0].2);
        assert_eq!(media[0].1, "movie.mp4");
        assert!(!media[1].2);
        assert_eq!(media[1].1, "song.mp3");
    }

    #[test]
    fn wave3a_svg_zoom_pseudos_table_slot_and_hit_rect() {
        let mut doc = html::parse_html(
            r#"<body style="margin:0;">
            <a id="lk" href="https://example.com"><svg id="ic" width="2em" height="2em" viewBox="0 0 16 16" style="color:#112233;"><path fill="currentColor" d="M0 0"/></svg></a>
            <div id="sh" style="width:100px; height:40px; box-shadow:2px 4px 6px 1px #000000;"></div>
            <span id="dot">Hi</span>
            <div id="absbox" style="position:relative; width:200px; height:50px;">Body</div>
            <table id="tbl" style="width:300px;">
              <tr id="r1" style="background:#eeeeee;"><td id="c1" width="100px" rowspan="5">A</td><td id="c2">B</td></tr>
              <tr id="rskip" style="display:none;"><td>Hidden</td></tr>
              <tr id="r2"><td>C</td></tr>
            </table>
            <video id="vc" controls src="v.mp4" style="display:block; width:300px; height:160px;"></video>
            <div id="host"></div>
            </body>"#,
        );
        let host = doc.get_element_by_id("host").unwrap();
        let light = doc.create_element("div", vec![("id".into(), "slotted".into())]);
        let lt = doc.create_text("Slotted");
        doc.append_child(light, lt);
        doc.append_child(host, light);
        let sr = doc.attach_shadow(host, true).unwrap();
        let wrap = doc.create_element("div", vec![]);
        let slot = doc.create_element("slot", vec![]);
        doc.append_child(wrap, slot);
        doc.append_child(sr, wrap);

        let sheet = css::parse_css(
            r#"
            #dot::before { content: ""; display: inline-block; width: 8px; height: 8px; background: #ff0000; }
            #absbox::after { content: "X"; position: absolute; right: 4px; top: 4px; width: 12px; height: 12px; }
            "#,
        );
        let styles = css::compute_styles(&doc, &[sheet.clone()], false, 1000.0, 600.0, None, None);
        let pseudos = css::compute_pseudo_styles(&doc, &[sheet], false, 1000.0, 600.0, None, None, &styles);
        let (root, _) = build_layout_ext(
            &doc,
            &styles,
            1000.0,
            600.0,
            2.0,
            None,
            &FixedMetrics,
            &HashMap::new(),
            &HashMap::new(),
            Some(&pseudos),
        );

        let (root1, _) = build_layout_ext(
            &doc,
            &styles,
            1000.0,
            600.0,
            1.0,
            None,
            &FixedMetrics,
            &HashMap::new(),
            &HashMap::new(),
            Some(&pseudos),
        );
        let find_node = |r: &LayoutBox, nid: NodeId| -> Option<RectF> {
            fn walk(b: &LayoutBox, nid: NodeId) -> Option<RectF> {
                if b.node == nid {
                    return Some(b.rect);
                }
                for c in &b.children {
                    if let Some(rc) = walk(c, nid) {
                        return Some(rc);
                    }
                }
                None
            }
            walk(r, nid)
        };
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let ic = find_box(&root1, doc.get_element_by_id("ic").unwrap()).unwrap();
        assert!(matches!(&ic.kind, BoxKind::Svg { xml, link_href, .. } if xml.contains("color=\"#112233\"") && link_href.as_deref() == Some("https://example.com")));
        assert!((ic.rect.w - 32.0).abs() < 0.5);
        let ic_hit = hit_test(&root1, ic.rect.x + 4.0, ic.rect.y + 4.0, 0.0, 0.0, 600.0).unwrap();
        assert_eq!(ic_hit.link_href.as_deref(), Some("https://example.com"));
        assert!((ic_hit.box_rect.w - 32.0).abs() < 0.5);

        let sh2 = find_box(&root, doc.get_element_by_id("sh").unwrap()).unwrap();
        assert!((sh2.style.box_shadows()[0].offset_x - 4.0).abs() < 0.1);
        assert!((sh2.style.box_shadows()[0].blur - 12.0).abs() < 0.1);
        assert!((sh2.style.box_shadows()[0].spread - 2.0).abs() < 0.1);

        let dot = find_box(&root1, doc.get_element_by_id("dot").unwrap());
        assert!(dot.is_some());
        let absbox = find_box(&root1, doc.get_element_by_id("absbox").unwrap()).unwrap();
        assert!(absbox.children.iter().any(|c| c.style.position == Position::Absolute));

        let c1_rect = find_node(&root1, doc.get_element_by_id("c1").unwrap()).unwrap();
        let c2_rect = find_node(&root1, doc.get_element_by_id("c2").unwrap()).unwrap();
        assert!((c1_rect.w - 100.0).abs() < 1.0);
        assert!((c2_rect.w - 200.0).abs() < 1.0);
        assert!(find_node(&root1, doc.get_element_by_id("r1").unwrap()).is_some());
        assert!(find_node(&root1, doc.get_element_by_id("rskip").unwrap()).is_none());

        let vc = find_box(&root1, doc.get_element_by_id("vc").unwrap()).unwrap();
        assert!(matches!(vc.kind, BoxKind::Video { controls: true, .. }));
        let vhit = hit_test(&root1, vc.rect.x + 10.0, vc.rect.y + 10.0, 0.0, 0.0, 600.0).unwrap();
        assert!((vhit.box_rect.w - 300.0).abs() < 0.5);

        assert!(find_node(&root1, light).is_some());
    }

    #[test]
    fn wave1b_form_controls_in_flex_grid_radio_and_iframe() {
        let doc = html::parse_html(
            r#"<body style="margin:0;">
              <div id="fl" style="display:flex; width:400px;">
                <input id="fl-in" type="text" value="hi">
                <button id="fl-btn">Go</button>
              </div>
              <div id="gr" style="display:grid; grid-template-columns: 1fr 1fr; width:400px;">
                <input id="gr-in" type="text" value="ok">
                <button id="gr-btn">Send</button>
              </div>
              <div id="opts" style="display:flex; gap:8px;">
                <input id="rad" type="radio" checked>
                <input id="chk" type="checkbox">
              </div>
              <iframe id="fr" src="https://example.com"></iframe>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        for (in_id, btn_id) in [("fl-in", "fl-btn"), ("gr-in", "gr-btn")] {
            let ib = find_box(&root, doc.get_element_by_id(in_id).unwrap()).unwrap();
            assert!(matches!(ib.kind, BoxKind::Input { .. }));
            let ih = hit_test(&root, ib.rect.x + 4.0, ib.rect.y + 4.0, 0.0, 0.0, 600.0).unwrap();
            assert!(ih.is_input);

            let bb = find_box(&root, doc.get_element_by_id(btn_id).unwrap()).unwrap();
            assert!(matches!(bb.kind, BoxKind::Button { .. }));
            let bh = hit_test(&root, bb.rect.x + 4.0, bb.rect.y + 4.0, 0.0, 0.0, 600.0).unwrap();
            assert!(bh.is_button);
        }

        let rad = find_box(&root, doc.get_element_by_id("rad").unwrap()).unwrap();
        assert!(matches!(rad.kind, BoxKind::Checkbox { checked: true, radio: true }));
        let chk = find_box(&root, doc.get_element_by_id("chk").unwrap()).unwrap();
        assert!(matches!(chk.kind, BoxKind::Checkbox { checked: false, radio: false }));

        let fr = find_box(&root, doc.get_element_by_id("fr").unwrap()).unwrap();
        assert!(matches!(fr.kind, BoxKind::Iframe { node } if node == doc.get_element_by_id("fr").unwrap()));
        assert!((fr.rect.w - 302.0).abs() < 0.5 || (fr.rect.w - 300.0).abs() < 0.5);
        assert!((fr.rect.h - 152.0).abs() < 0.5 || (fr.rect.h - 150.0).abs() < 0.5);
    }

    #[test]
    fn wave1b_pass2_picture_img_and_range_color_inputs() {
        let doc = html::parse_html(
            r##"<body style="margin:0;">
              <picture>
                <source type="image/webp" srcset="blk.webp 1x, blk2.webp 2x">
                <img id="blk-img" style="display:block;" src="blk.jpg">
              </picture>
              <p><img id="inl-img" srcset="inl1.png 1x, inl2.png 2x" src="inl.jpg"></p>
              <input id="rng" type="range" min="10" max="50" value="30">
              <input id="clr" type="color" value="#ff00aa">
            </body>"##,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let blk = find_box(&root, doc.get_element_by_id("blk-img").unwrap()).unwrap();
        assert!(matches!(&blk.kind, BoxKind::Image { src, .. } if src == "blk.webp"));

        let inl = find_box(&root, doc.get_element_by_id("inl-img").unwrap()).unwrap();
        assert!(matches!(&inl.kind, BoxKind::Image { src, .. } if src == "inl1.png"));

        let rng = find_box(&root, doc.get_element_by_id("rng").unwrap()).unwrap();
        assert!(matches!(&rng.kind, BoxKind::Input { input_kind: 1, placeholder, value, .. } if placeholder == "10:50" && value == "30"));
        assert!((rng.rect.w - 150.0).abs() < 0.5);
        assert!((rng.rect.h - 24.0).abs() < 0.5);

        let clr = find_box(&root, doc.get_element_by_id("clr").unwrap()).unwrap();
        assert!(matches!(&clr.kind, BoxKind::Input { input_kind: 2, value, .. } if value == "#ff00aa"));
        assert!((clr.rect.w - 44.0).abs() < 0.5);
        assert!((clr.rect.h - 28.0).abs() < 0.5);
    }

    #[test]
    fn pass3_wave1b_iframe_file_image_select_density_find_and_sel2d() {
        let mut doc = html::parse_html(
            r##"<body style="margin:0; font-size:16px;">
              <iframe id="ifr-def" src="https://example.com"></iframe>
              <iframe id="ifr-css" style="width:420px; height:210px;"></iframe>
              <input id="fi" type="file">
              <input id="img-btn" type="image" src="go.png" alt="Go" width="48" height="24">
              <input id="img-fallback" type="image" alt="SendNow">
              <select id="sel">
                <option value="">Empty</option>
                <option value="a" selected>Alpha</option>
                <option value="b" selected>Beta</option>
              </select>
              <img id="hi" srcset="hi@2x.png 2x" src="lo.png">
              <div id="sc" style="overflow:auto; width:300px; height:40px;">
                <p style="margin:0;">alpha needle one</p>
                <p style="margin:0;">beta needle two</p>
              </div>
              <div id="fix" style="position:fixed; top:10px; left:20px;">fixed needle</div>
              <div id="txt" style="width:600px;">
                <p style="margin:0;">Hello World</p>
                <p style="margin:0;">Second Line</p>
              </div>
            </body>"##,
        );

        let fi_id = doc.get_element_by_id("fi").unwrap();
        let sel_id = doc.get_element_by_id("sel").unwrap();
        let sc_id = doc.get_element_by_id("sc").unwrap();
        let ifr_def_id = doc.get_element_by_id("ifr-def").unwrap();
        let ifr_css_id = doc.get_element_by_id("ifr-css").unwrap();

        let mut img_sizes = HashMap::new();
        img_sizes.insert("hi@2x.png".to_string(), (200, 100));
        img_sizes.insert("go.png".to_string(), (48, 24));

        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &img_sizes);

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let b_ifr_def = find_box(&root, ifr_def_id).unwrap();
        assert!(matches!(b_ifr_def.kind, BoxKind::Iframe { node } if node == ifr_def_id));
        assert!((b_ifr_def.rect.w - 300.0).abs() <= 2.5);
        assert!((b_ifr_def.rect.h - 150.0).abs() <= 2.5);

        let b_ifr_css = find_box(&root, ifr_css_id).unwrap();
        assert!(matches!(b_ifr_css.kind, BoxKind::Iframe { node } if node == ifr_css_id));
        assert!((b_ifr_css.rect.w - 420.0).abs() <= 2.5);
        assert!((b_ifr_css.rect.h - 210.0).abs() <= 2.5);

        let b_fi0 = find_box(&root, fi_id).unwrap();
        assert!(matches!(&b_fi0.kind, BoxKind::Input { input_kind: 3, value, .. } if value == "Choose File"));

        let b_img_btn = find_box(&root, doc.get_element_by_id("img-btn").unwrap()).unwrap();
        assert!(matches!(&b_img_btn.kind, BoxKind::Image { src, alt, .. } if src == "go.png" && alt == "Go"));
        let b_img_fb = find_box(&root, doc.get_element_by_id("img-fallback").unwrap()).unwrap();
        assert!(matches!(&b_img_fb.kind, BoxKind::Button { label } if label == "SendNow"));

        let b_sel0 = find_box(&root, sel_id).unwrap();
        assert!(matches!(&b_sel0.kind, BoxKind::Select { selected_label } if selected_label == "Beta"));

        let b_hi = find_box(&root, doc.get_element_by_id("hi").unwrap()).unwrap();
        assert!((b_hi.rect.w - 100.0).abs() < 0.5);
        assert!((b_hi.rect.h - 50.0).abs() < 0.5);

        doc.set_file_input(
            fi_id,
            vec![crate::web::dom::SelectedFile {
                name: "notes.txt".into(),
                mime: "text/plain".into(),
                bytes: b"hi".to_vec(),
            }],
        );
        assert!(doc.set_select_value(sel_id, ""));
        let styles2 = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root2, _) = build_layout(&doc, &styles2, 1000.0, 600.0, 1.0, None, &FixedMetrics, &img_sizes);
        let b_fi1 = find_box(&root2, fi_id).unwrap();
        assert!(matches!(&b_fi1.kind, BoxKind::Input { input_kind: 3, value, .. } if value == "Choose File · notes.txt"));
        let b_sel1 = find_box(&root2, sel_id).unwrap();
        assert!(matches!(&b_sel1.kind, BoxKind::Select { selected_label } if selected_label == "Empty"));

        let mut scrolls = HashMap::new();
        scrolls.insert(sc_id, (5.0, 22.0));
        let matches = find_text_matches_ext(&root2, "needle", &scrolls);
        assert_eq!(matches.len(), 3);
        assert!(!matches[0].is_fixed);
        assert!((matches[0].scroll_dx - 5.0).abs() < 0.1);
        assert!((matches[0].scroll_dy - 22.0).abs() < 0.1);
        assert!(!matches[1].is_fixed);
        assert!((matches[1].scroll_dy - 22.0).abs() < 0.1);
        assert!(matches[2].is_fixed);
        assert!((matches[2].scroll_dx).abs() < 0.1);
        assert!((matches[2].scroll_dy).abs() < 0.1);

        let txt_box = find_box(&root2, doc.get_element_by_id("txt").unwrap()).unwrap();
        let line1 = &txt_box.children[0];
        let line2 = &txt_box.children[1];
        let l1_y = line1.rect.y + line1.rect.h * 0.5;
        let l2_y = line2.rect.y + line2.rect.h * 0.5;
        let cw = 16.0 * 0.55;
        let part_fwd = extract_selected_text_2d(
            &root2,
            TextSel { x0: line1.rect.x + cw * 2.0, y0: l1_y, x1: line1.rect.x + cw * 8.0, y1: l1_y },
            &HashMap::new(),
        );
        assert_eq!(part_fwd, "llo Wo");
        let part_rev = extract_selected_text_2d(
            &root2,
            TextSel { x0: line1.rect.x + cw * 8.0, y0: l1_y, x1: line1.rect.x + cw * 2.0, y1: l1_y },
            &HashMap::new(),
        );
        assert_eq!(part_rev, "llo Wo");

        let multi = extract_selected_text_2d(
            &root2,
            TextSel { x0: line1.rect.x + cw * 6.0, y0: l1_y, x1: line2.rect.x + cw * 6.0, y1: l2_y },
            &HashMap::new(),
        );
        assert_eq!(multi, "World\nSecond");
        let multi_rev = extract_selected_text_2d(
            &root2,
            TextSel { x0: line2.rect.x + cw * 6.0, y0: l2_y, x1: line1.rect.x + cw * 6.0, y1: l1_y },
            &HashMap::new(),
        );
        assert_eq!(multi_rev, "World\nSecond");

        let sc_box = find_box(&root2, sc_id).unwrap();
        let sc_top_y = sc_box.rect.y + 8.0;
        let sc_scrolled_xy = extract_selected_text_2d(
            &root2,
            TextSel { x0: sc_box.rect.x, y0: sc_top_y, x1: sc_box.rect.x + 250.0, y1: sc_top_y },
            &scrolls,
        );
        assert_eq!(sc_scrolled_xy, "eta needle two");
        let mut scrolls_v = HashMap::new();
        scrolls_v.insert(sc_id, (0.0, 22.0));
        let sc_scrolled_y = extract_selected_text_2d(
            &root2,
            TextSel { x0: sc_box.rect.x, y0: sc_top_y, x1: sc_box.rect.x + 250.0, y1: sc_top_y },
            &scrolls_v,
        );
        assert_eq!(sc_scrolled_y, "beta needle two");
    }

    #[test]
    fn pass4_wave1b_inline_pct_aspect_ratio_sticky_grid_button_borderbox_and_sel2d() {
        let doc = html::parse_html(
            r##"<body style="margin:0; font-size:16px;">
                <div id="static-wrap" style="width:400px;">
                    <img id="pct-img" src="pic.png" style="width:50%;">
                    <span id="ib-pct" style="display:inline-block; width:50%; height:20px;">Half</span>
                </div>
                <div id="ar-w" style="width:320px; aspect-ratio:16/9;"></div>
                <div id="ar-h" style="height:100px; aspect-ratio:2/1;"></div>
                <div id="ar-bb" style="width:200px; padding:20px; box-sizing:border-box; aspect-ratio:2/1;"></div>
                <div id="ar-tall" style="width:200px; aspect-ratio:2/1;"><div style="height:180px;"></div></div>
                <img id="img-bb" src="sq.png" style="display:block; width:100px; height:100px; padding:10px; border:5px solid #000; box-sizing:border-box;">
                <div id="sticky-sc" style="overflow-y:auto; width:300px; height:100px;">
                    <div id="sticky-hdr" style="position:sticky; top:10px; height:20px;">Header</div>
                    <div style="height:400px;">Body</div>
                </div>
                <div id="grid-span" style="display:grid; grid-template-columns:100px 100px; row-gap:10px; width:200px;">
                    <div id="g-tall" style="grid-row:span 2; height:120px;">Tall</div>
                    <div id="g-r1" style="height:30px;">R1</div>
                    <div id="g-r2" style="height:30px;">R2</div>
                </div>
                <div id="grid-neg" style="display:grid; grid-template-columns:100px 100px; row-gap:10px; width:200px;">
                    <div id="g-side" style="grid-column:1; grid-row:1 / -1;">Side</div>
                    <div style="height:30px;">A</div>
                    <div style="height:30px;">B</div>
                    <div style="height:30px;">C</div>
                </div>
                <div id="grid-end" style="display:grid; grid-template-columns:100px 100px 100px; width:300px;">
                    <div id="g-s2e4" style="grid-column:span 2 / 4; height:20px;">EndSpan</div>
                </div>
                <button id="icon-btn"><svg id="btn-svg" width="16" height="16"></svg><span>Go</span></button>
                <button id="flex-btn" style="display:flex; gap:6px;"><svg width="16" height="16"></svg><span>Flex</span></button>
                <button id="leaf-btn" style="width:120px; height:40px; padding:4px 10px; box-sizing:border-box;">Save</button>
                <input id="clamped-in" style="width:300px; max-width:150px; min-height:44px; box-sizing:border-box;">
                <div id="fixed-hdr" style="position:fixed; top:10px; left:20px; width:200px; height:24px;">Fixed Bar</div>
            </body>"##,
        );

        let mut img_sizes = HashMap::new();
        img_sizes.insert("pic.png".to_string(), (200, 100));
        img_sizes.insert("sq.png".to_string(), (100, 100));
        let sticky_sc_id = doc.get_element_by_id("sticky-sc").unwrap();
        let mut box_scrolls = HashMap::new();
        box_scrolls.insert(sticky_sc_id, (0.0, 150.0));

        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let (root, _) = build_layout_ext(
            &doc, &styles, 1000.0, 600.0, 1.0, None, &FixedMetrics, &img_sizes, &box_scrolls, None,
        );

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let pct_img = find_box(&root, doc.get_element_by_id("pct-img").unwrap()).unwrap();
        assert!((pct_img.rect.w - 200.0).abs() < 0.5, "expected 200, got {}", pct_img.rect.w);
        assert!((pct_img.rect.h - 100.0).abs() < 0.5, "expected 100, got {}", pct_img.rect.h);

        let ib_pct = find_box(&root, doc.get_element_by_id("ib-pct").unwrap()).unwrap();
        assert!((ib_pct.rect.w - 200.0).abs() < 0.5, "expected 200 (no double %), got {}", ib_pct.rect.w);

        let ar_w = find_box(&root, doc.get_element_by_id("ar-w").unwrap()).unwrap();
        assert!((ar_w.rect.h - 180.0).abs() < 0.5, "got {}", ar_w.rect.h);
        let ar_h = find_box(&root, doc.get_element_by_id("ar-h").unwrap()).unwrap();
        assert!((ar_h.rect.w - 200.0).abs() < 0.5, "got {}", ar_h.rect.w);
        let ar_bb = find_box(&root, doc.get_element_by_id("ar-bb").unwrap()).unwrap();
        assert!((ar_bb.rect.w - 200.0).abs() < 0.5 && (ar_bb.rect.h - 100.0).abs() < 0.5);
        let ar_tall = find_box(&root, doc.get_element_by_id("ar-tall").unwrap()).unwrap();
        assert!((ar_tall.rect.h - 180.0).abs() < 0.5);

        let img_bb = find_box(&root, doc.get_element_by_id("img-bb").unwrap()).unwrap();
        assert!((img_bb.rect.w - 100.0).abs() < 0.5, "got {}", img_bb.rect.w);
        assert!((img_bb.rect.h - 100.0).abs() < 0.5, "got {}", img_bb.rect.h);

        let sticky_sc = find_box(&root, sticky_sc_id).unwrap();
        let sticky_hdr = find_box(&root, doc.get_element_by_id("sticky-hdr").unwrap()).unwrap();
        assert!(sticky_hdr.sticky_bounds.unwrap().h >= 400.0);
        let sp_top = sticky_sc.rect.y + sticky_sc.scroll_y;
        let sd = sticky_delta_in_port(sticky_hdr, sp_top);
        assert!((sd - 160.0).abs() < 1.0, "expected ~160, got {sd}");
        let hit_sticky = hit_test(&root, sticky_sc.rect.x + 20.0, sticky_sc.rect.y + 15.0, 0.0, 0.0, 600.0).unwrap();
        assert_eq!(hit_sticky.node, sticky_hdr.children[0].node);

        let grid_span = find_box(&root, doc.get_element_by_id("grid-span").unwrap()).unwrap();
        assert!((grid_span.rect.h - 120.0).abs() < 0.5, "grid span height: {}", grid_span.rect.h);
        let grid_neg = find_box(&root, doc.get_element_by_id("grid-neg").unwrap()).unwrap();
        let g_side = find_box(&root, doc.get_element_by_id("g-side").unwrap()).unwrap();
        assert!((grid_neg.rect.h - 110.0).abs() < 0.5, "grid neg height: {}", grid_neg.rect.h);
        assert!((g_side.rect.h - 110.0).abs() < 0.5, "side height: {}", g_side.rect.h);
        let g_s2e4 = find_box(&root, doc.get_element_by_id("g-s2e4").unwrap()).unwrap();
        assert!((g_s2e4.rect.x - 100.0).abs() < 0.5 && (g_s2e4.rect.w - 200.0).abs() < 0.5);

        let icon_btn = find_box(&root, doc.get_element_by_id("icon-btn").unwrap()).unwrap();
        assert!(matches!(icon_btn.kind, BoxKind::Container));
        assert!(find_box(icon_btn, doc.get_element_by_id("btn-svg").unwrap()).is_some());
        let flex_btn = find_box(&root, doc.get_element_by_id("flex-btn").unwrap()).unwrap();
        assert!(matches!(flex_btn.kind, BoxKind::Container));
        let leaf_btn = find_box(&root, doc.get_element_by_id("leaf-btn").unwrap()).unwrap();
        assert!(matches!(leaf_btn.kind, BoxKind::Button { .. }));
        assert!((leaf_btn.rect.w - 120.0).abs() < 0.5 && (leaf_btn.rect.h - 40.0).abs() < 0.5);
        let clamped_in = find_box(&root, doc.get_element_by_id("clamped-in").unwrap()).unwrap();
        assert!((clamped_in.rect.w - 150.0).abs() < 0.5 && (clamped_in.rect.h - 44.0).abs() < 0.5);

        let fixed_sel = extract_selected_text_2d_scrolled(
            &root,
            TextSel { x0: 20.0, y0: 518.0, x1: 200.0, y1: 518.0 },
            0.0,
            500.0,
            &box_scrolls,
        );
        assert_eq!(fixed_sel, "Fixed Bar");

        let fm_body = find_text_matches_ext(&root, "Body", &box_scrolls);
        assert_eq!(fm_body.len(), 1);
        assert!(fm_body[0].clip_rect.is_some());
        let (sc_node, _sx, _sy) = fm_body[0].scroll_container.expect("scroll_container");
        assert_eq!(sc_node, sticky_sc_id);
    }

    #[test]
    fn pass5_wave1b_grid_bounds_button_pointer_and_depth_guard() {
        let doc = html::parse_html(
            r#"<html><body>
                <div id="g-loop" style="display:grid; grid-template-columns:100px; width:100px;">
                    <div style="grid-row:1 / -1; height:20px;">Full</div>
                    <div style="height:20px;">Second</div>
                </div>
                <div id="g-huge" style="display:grid; grid-template-columns:100px; width:100px;">
                    <div style="grid-row:9999999; height:20px;">Far</div>
                    <div style="grid-row:span 9999999; height:20px;">Span</div>
                    <div style="grid-row:-2147483648; height:20px;">Min</div>
                </div>
                <button id="ptr-btn" style="cursor:pointer"><span>Submit</span></button>
            </body></html>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let empty_imgs = HashMap::new();
        let (root, total_h) = build_layout(&doc, &styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &empty_imgs);
        assert!(total_h.is_finite());

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let g_loop = find_box(&root, doc.get_element_by_id("g-loop").unwrap()).unwrap();
        assert!(g_loop.rect.h.is_finite() && g_loop.children.len() == 2);
        let g_huge = find_box(&root, doc.get_element_by_id("g-huge").unwrap()).unwrap();
        assert!(g_huge.rect.h.is_finite() && g_huge.children.len() == 3);

        let btn = find_box(&root, doc.get_element_by_id("ptr-btn").unwrap()).unwrap();
        let text_run = btn
            .children
            .iter()
            .find(|c| matches!(c.kind, BoxKind::TextRun { .. }))
            .expect("button TextRun child");
        let hit = hit_test(
            &root,
            text_run.rect.x + text_run.rect.w * 0.5,
            text_run.rect.y + text_run.rect.h * 0.5,
            0.0,
            0.0,
            600.0,
        )
        .expect("hit button text");
        assert_eq!(hit.node, text_run.node);
        assert_eq!(hit.cursor, CursorKind::Pointer);

        let deep_html = format!("<html><body>{}Leaf{}</body></html>", "<div>".repeat(320), "</div>".repeat(320));
        let deep_doc = html::parse_html(&deep_html);
        let deep_styles = css::compute_styles(&deep_doc, &[], false, 800.0, 600.0, None, None);
        let (_deep_root, deep_h) = build_layout(&deep_doc, &deep_styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &empty_imgs);
        assert!(deep_h.is_finite());
    }

    #[test]
    fn pass6_wave1b_intrinsic_width_depth_guard() {
        let mut doc = html::parse_html(
            r#"<html><body><div id="ib" style="display:inline-block"></div><div id="fl" style="display:flex"></div></body></html>"#,
        );
        for host_id in ["ib", "fl"] {
            let mut cur = doc.get_element_by_id(host_id).unwrap();
            for _ in 0..500 {
                let next = doc.create_element("div", Vec::new());
                doc.append_child(cur, next);
                cur = next;
            }
            let txt = doc.create_text("Leaf");
            doc.append_child(cur, txt);
        }
        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let empty_imgs = HashMap::new();
        let (_root, total_h) = build_layout(&doc, &styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &empty_imgs);
        assert!(total_h.is_finite());
    }

    #[test]
    fn pass7_collect_select_options_iterative_deep_nesting_and_ordering() {
        let ord_doc = html::parse_html(
            r#"<html><body><select id="ord"><option>One</option><optgroup><option>Two</option><div><option>Three</option></div></optgroup><option>Four</option></select></body></html>"#,
        );
        let ord_sel = ord_doc.get_element_by_id("ord").unwrap();
        let mut ord_opts = Vec::new();
        collect_select_options(&ord_doc, ord_sel, &mut ord_opts);
        assert_eq!(ord_opts, vec!["One", "Two", "Three", "Four"]);

        let mut doc = html::parse_html(r#"<html><body><select id="deep"></select></body></html>"#);
        let sel = doc.get_element_by_id("deep").unwrap();
        let first_opt = doc.create_element("option", Vec::new());
        let first_txt = doc.create_text("First");
        doc.append_child(first_opt, first_txt);
        doc.append_child(sel, first_opt);

        let mut cur = sel;
        for i in 0..2_000 {
            let tag = if i % 2 == 0 { "optgroup" } else { "div" };
            let next = doc.create_element(tag, Vec::new());
            doc.append_child(cur, next);
            cur = next;
        }
        let deep_opt = doc.create_element("option", Vec::new());
        let deep_txt = doc.create_text("Deep");
        doc.append_child(deep_opt, deep_txt);
        doc.append_child(cur, deep_opt);

        let last_opt = doc.create_element("option", Vec::new());
        let last_txt = doc.create_text("Last");
        doc.append_child(last_opt, last_txt);
        doc.append_child(sel, last_opt);

        let mut deep_opts = Vec::new();
        collect_select_options(&doc, sel, &mut deep_opts);
        assert_eq!(deep_opts, vec!["First", "Deep", "Last"]);

        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let empty_imgs = HashMap::new();
        let (_root, total_h) = build_layout(&doc, &styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &empty_imgs);
        assert!(total_h.is_finite());
    }

    #[test]
    fn wave3a_display_contents_list_style_none_and_intrinsic_width_cache() {
        use std::cell::Cell;

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        fn has_bullet(b: &LayoutBox) -> bool {
            b.children.iter().any(|c| matches!(&c.kind, BoxKind::TextRun { text, .. } if text == "•"))
        }

        let doc = html::parse_html(
            r#"<html><body>
                <div id="fl" style="display:flex; column-gap:10px; width:400px;">
                    <div id="dc1" style="display:contents">
                        <div id="dc2" style="display:contents">
                            <div id="f1" style="width:60px; height:20px;">One</div>
                            <div id="f2" style="width:80px; height:20px;">Two</div>
                        </div>
                    </div>
                </div>
                <div id="gr" style="display:grid; grid-template-columns:100px 100px; column-gap:10px; width:210px;">
                    <div id="gdc" style="display:contents">
                        <div id="g1" style="height:20px;">G1</div>
                        <div id="g2" style="height:20px;">G2</div>
                    </div>
                </div>
                <div id="blk">
                    <div id="bdc" style="display:contents">
                        <p id="p1">Alpha</p>
                        <p id="p2">Beta</p>
                    </div>
                </div>
                <ul id="ul-none" style="list-style:none">
                    <li id="li-none">Nav</li>
                    <li id="li-disc" style="list-style-type:disc">Disc</li>
                </ul>
                <ul id="ul-def">
                    <li id="li-def">Default</li>
                </ul>
            </body></html>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let empty_imgs = HashMap::new();
        let (root, total_h) = build_layout(&doc, &styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &empty_imgs);
        assert!(total_h.is_finite());

        assert!(find_box(&root, doc.get_element_by_id("dc1").unwrap()).is_none());
        assert!(find_box(&root, doc.get_element_by_id("dc2").unwrap()).is_none());
        let fl = find_box(&root, doc.get_element_by_id("fl").unwrap()).unwrap();
        assert_eq!(fl.children.len(), 2);
        let f1 = find_box(&root, doc.get_element_by_id("f1").unwrap()).unwrap();
        let f2 = find_box(&root, doc.get_element_by_id("f2").unwrap()).unwrap();
        assert!((f2.rect.x - (f1.rect.x + 60.0 + 10.0)).abs() < 0.5);
        assert!((f2.rect.y - f1.rect.y).abs() < 0.5);

        assert!(find_box(&root, doc.get_element_by_id("gdc").unwrap()).is_none());
        let g1 = find_box(&root, doc.get_element_by_id("g1").unwrap()).unwrap();
        let g2 = find_box(&root, doc.get_element_by_id("g2").unwrap()).unwrap();
        assert!((g1.rect.w - 100.0).abs() < 0.5);
        assert!((g2.rect.x - (g1.rect.x + 110.0)).abs() < 0.5);

        assert!(find_box(&root, doc.get_element_by_id("bdc").unwrap()).is_none());
        let blk = find_box(&root, doc.get_element_by_id("blk").unwrap()).unwrap();
        assert_eq!(blk.children.len(), 2);
        assert_eq!(blk.children[0].node, doc.get_element_by_id("p1").unwrap());
        assert_eq!(blk.children[1].node, doc.get_element_by_id("p2").unwrap());

        let li_none = find_box(&root, doc.get_element_by_id("li-none").unwrap()).unwrap();
        let li_disc = find_box(&root, doc.get_element_by_id("li-disc").unwrap()).unwrap();
        let li_def = find_box(&root, doc.get_element_by_id("li-def").unwrap()).unwrap();
        assert!(!has_bullet(li_none));
        assert!(has_bullet(li_disc));
        assert!(has_bullet(li_def));

        let deep_dc = format!(
            "<html><body>{}<p id=\"leaf\">ok</p>{}</body></html>",
            "<div style=\"display:contents\">".repeat(24),
            "</div>".repeat(24)
        );
        let deep_dc_doc = html::parse_html(&deep_dc);
        let deep_dc_styles = css::compute_styles(&deep_dc_doc, &[], false, 800.0, 600.0, None, None);
        let (_deep_dc_root, deep_dc_h) = build_layout(&deep_dc_doc, &deep_dc_styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &empty_imgs);
        assert!(deep_dc_h.is_finite());

        struct CountingMetrics(Cell<usize>);
        impl TextMetrics for CountingMetrics {
            fn measure(&self, text: &str, font_px: f32, _w: u16, _i: bool, _m: bool, _f: &[String]) -> (f32, f32) {
                self.0.set(self.0.get() + 1);
                (text.chars().count() as f32 * font_px * 0.55, font_px * 1.2)
            }
        }

        let mut nested_doc = html::parse_html(r#"<html><body><div id="root-flex" style="display:flex"></div></body></html>"#);
        let mut cur = nested_doc.get_element_by_id("root-flex").unwrap();
        let mut flex_nodes = Vec::new();
        for _ in 0..32 {
            let next = nested_doc.create_element("div", vec![("style".into(), "display:flex; padding:1px;".into())]);
            let sp = nested_doc.create_element("span", Vec::new());
            let txt = nested_doc.create_text("Item");
            nested_doc.append_child(sp, txt);
            nested_doc.append_child(next, sp);
            nested_doc.append_child(cur, next);
            flex_nodes.push(next);
            cur = next;
        }
        let nested_styles = css::compute_styles(&nested_doc, &[], false, 2000.0, 600.0, None, None);
        let counter = CountingMetrics(Cell::new(0));
        let (_nroot, nh) = build_layout(&nested_doc, &nested_styles, 2000.0, 600.0, 1.0, None, &counter, &empty_imgs);
        assert!(nh.is_finite() && nh > 0.0);
        assert!(counter.0.get() < 200, "expected cached linear measurements, got {}", counter.0.get());

        let empty_scrolls = HashMap::new();
        let probe_counter = CountingMetrics(Cell::new(0));
        let ctx = BuildCtx {
            focused: None,
            metrics: &probe_counter,
            img_sizes: &empty_imgs,
            video_sizes: None,
            box_scrolls: &empty_scrolls,
            pseudos: None,
            intrinsic_w_cache: RefCell::new(HashMap::new()),
            layout_cache: None,
            container_env: None,
            active_containers: RefCell::new(Vec::new()),
            active_floats: RefCell::new(Vec::new()),
            root_fs: 16.0,
            has_shadow_roots: false,
        };
        let w0 = intrinsic_width(&nested_doc, &nested_styles, flex_nodes[0], &ctx, 2000.0);
        let after_first = probe_counter.0.get();
        assert!(w0 > 0.0 && after_first > 0);
        assert!(ctx.intrinsic_w_cache.borrow().len() >= flex_nodes.len());
        for &nid in &flex_nodes {
            let w_cached = intrinsic_width(&nested_doc, &nested_styles, nid, &ctx, 1800.0);
            assert!(w_cached > 0.0);
        }
        assert_eq!(probe_counter.0.get(), after_first);
    }

    #[test]
    fn block_in_inline_splitting_react_partial_header_and_oof_dropdown() {
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let doc = html::parse_html(
            r#"<body style="margin:0;">
                <react-partial>
                    <header id="hdr" style="position:relative; padding:12px;">
                        <h2 id="vh" style="position:absolute; width:1px; height:1px; padding:0; margin:-1px; border:0; overflow:hidden; white-space:nowrap;">Navigation Menu</h2>
                        <button id="prod-btn">Products</button>
                        <div id="dd" style="position:absolute; visibility:hidden; opacity:0; width:100%;">
                            <span style="width:min(100%, 240px);">
                                <img id="promo" src="promo.png" width="240" height="150" style="width:100%; height:auto;">
                            </span>
                        </div>
                    </header>
                </react-partial>
                <main id="main"><p id="main-p">Visible Main</p></main>
                <a id="card-link" href="https://example.com/card"><div id="card-blk" style="height:30px;">Card</div></a>
                <div style="padding-top:20px;">
                    <span style="position:relative;">
                        <div style="height:24px;">Anchor</div>
                        <div id="rel-abs" style="position:absolute; top:5px; left:10px; width:40px; height:12px;">Tip</div>
                    </span>
                </div>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1920.0, 1080.0, None, None);
        let mut img_sizes = HashMap::new();
        img_sizes.insert("promo.png".to_string(), (240, 150));
        let (root, total_h) = build_layout(&doc, &styles, 1920.0, 1080.0, 1.0, None, &FixedMetrics, &img_sizes);
        assert!(total_h.is_finite());

        let hdr = find_box(&root, doc.get_element_by_id("hdr").unwrap()).expect("header box");
        let main = find_box(&root, doc.get_element_by_id("main").unwrap()).expect("main box");
        let vh = find_box(&root, doc.get_element_by_id("vh").unwrap()).expect("visuallyHidden h2 box");
        let dd = find_box(&root, doc.get_element_by_id("dd").unwrap()).expect("dropdown box");

        assert!(hdr.rect.h > 0.0 && hdr.rect.h < 200.0, "expected compact header height, got {}", hdr.rect.h);
        assert!(
            main.rect.y < 200.0 && (main.rect.y - (hdr.rect.y + hdr.rect.h)).abs() < 24.0,
            "expected main immediately below header, header_bottom={}, main_y={}",
            hdr.rect.y + hdr.rect.h,
            main.rect.y
        );
        assert!((vh.rect.w - 1.0).abs() < 0.01 && (vh.rect.h - 1.0).abs() < 0.01, "vh rect={:?}", vh.rect);
        assert_eq!(vh.style.position, Position::Absolute);
        assert!(vh.style.clips_overflow());
        assert!(
            vh.children
                .iter()
                .filter(|c| matches!(c.kind, BoxKind::TextRun { .. }))
                .all(|c| !is_promoted_child(c)),
            "TextRun inside visuallyHidden must not be promoted"
        );
        assert_eq!(dd.style.position, Position::Absolute);
        assert_eq!(dd.style.visibility, css::Visibility::Hidden);

        let card_blk = find_box(&root, doc.get_element_by_id("card-blk").unwrap()).expect("card block");
        let card_tr = card_blk
            .children
            .iter()
            .find(|c| matches!(c.kind, BoxKind::TextRun { .. }))
            .expect("card TextRun");
        assert!(matches!(
            &card_tr.kind,
            BoxKind::TextRun { link_href: Some(h), .. } if h == "https://example.com/card"
        ));

        let rel_abs = find_box(&root, doc.get_element_by_id("rel-abs").unwrap()).expect("rel-abs box");
        assert!((rel_abs.rect.x - 10.0).abs() < 0.5, "rel_abs x={}", rel_abs.rect.x);
        assert!(rel_abs.rect.y >= main.rect.y, "rel_abs y={} should anchor to relative inline", rel_abs.rect.y);
    }

    #[test]
    fn intrinsic_width_ignores_out_of_flow_absolute_children_in_block() {
        let doc = html::parse_html(
            r#"<html><body>
                <div id="blk">
                    <div style="width:120px; height:20px;">Short</div>
                    <div style="position:absolute; width:800px; height:200px;">Wide Dropdown</div>
                </div>
                <div id="nav-li">
                    <button style="width:90px;">Products</button>
                    <div style="position:absolute; width:800px; height:200px;">Wide Dropdown</div>
                </div>
            </body></html>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1200.0, 800.0, None, None);
        let empty_imgs = HashMap::new();
        let empty_scrolls = HashMap::new();
        let ctx = BuildCtx {
            focused: None,
            metrics: &FixedMetrics,
            img_sizes: &empty_imgs,
            video_sizes: None,
            box_scrolls: &empty_scrolls,
            pseudos: None,
            intrinsic_w_cache: RefCell::new(HashMap::new()),
            layout_cache: None,
            container_env: None,
            active_containers: RefCell::new(Vec::new()),
            active_floats: RefCell::new(Vec::new()),
            root_fs: 16.0,
            has_shadow_roots: false,
        };

        let blk_w = intrinsic_width(&doc, &styles, doc.get_element_by_id("blk").unwrap(), &ctx, 1200.0);
        assert!((blk_w - 120.0).abs() < 0.5, "expected ~120px, got {blk_w}");

        let nav_w = intrinsic_width(&doc, &styles, doc.get_element_by_id("nav-li").unwrap(), &ctx, 1200.0);
        assert!(nav_w < 200.0 && nav_w >= 90.0, "expected button width (~94px), got {nav_w}");
    }

    #[test]
    fn text_node_style_resets_box_and_stacking_props_while_preserving_inherited() {
        let doc = html::parse_html(
            r#"<html><body>
                <div id="box" style="position:relative; z-index:42; opacity:0.5; background:#ff0000; border:2px solid #00ff00; overflow:hidden; color:#123456; font-size:22px; visibility:hidden;">Hello</div>
            </body></html>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let box_id = doc.get_element_by_id("box").unwrap();
        let text_id = doc.nodes[box_id.0].children[0];
        let parent_st = &styles[box_id.0];

        let tst = text_node_style(&doc, &styles, text_id, parent_st);
        assert_eq!(tst.position, Position::Static);
        assert_eq!(tst.z_index, None);
        assert!((tst.opacity - 1.0).abs() < 1e-6);
        assert_eq!(tst.background, css::Color::TRANSPARENT);
        assert_eq!(*tst.background_image(), BackgroundImage::None);
        assert_eq!(tst.overflow_x, Overflow::Visible);
        assert_eq!(tst.overflow_y, Overflow::Visible);
        assert!(tst.transform().is_empty());
        assert_eq!(tst.border_width, Edges::default());
        assert_eq!(tst.color, css::Color { r: 0x12, g: 0x34, b: 0x56, a: 255 });
        assert!((tst.font_size - 22.0).abs() < 1e-4);
        assert_eq!(tst.visibility, css::Visibility::Hidden);

        let leaf = LayoutBox::leaf(
            text_id,
            RectF { x: 0.0, y: 0.0, w: 50.0, h: 26.0 },
            tst,
            BoxKind::TextRun { text: "Hello".into(), link_href: None, link_node: None },
        );
        assert!(!is_promoted_child(&leaf));
    }

    #[test]
    fn phase2b_layout_cache_reuses_clean_subtrees_and_invalidates_dirty() {
        use std::rc::Rc;

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let mut doc = html::parse_html(
            r#"<body style="margin:0;">
                <div id="s1" style="width:200px; height:40px;"><p>One</p></div>
                <div id="s2" style="width:200px; height:50px;"><p>Two</p></div>
                <div id="s3" style="width:200px; height:60px;"><p>Three</p></div>
            </body>"#,
        );
        let sheet = Rc::new(css::parse_css(""));
        let index = CompiledStyleIndex::build(&[sheet], false, 800.0, 600.0);
        let mut styles = Vec::new();
        css::compute_styles_incremental(
            &mut doc,
            &index,
            false,
            800.0,
            600.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        let imgs = HashMap::new();
        let scrolls = HashMap::new();
        let mut cache = LayoutCache::new();
        assert!(cache.is_empty());

        let (root1, h1) = build_layout_ng(
            &doc,
            &styles,
            800.0,
            600.0,
            1.0,
            None,
            &FixedMetrics,
            &imgs,
            &scrolls,
            None,
            Some(&mut cache),
            None,
        );
        assert_eq!(cache.hits(), 0);
        assert!(cache.misses() >= 4);
        assert!(!cache.is_empty());
        assert!(cache.len() >= 4);
        assert!((h1 - 150.0).abs() < 1.0, "h1={h1}");

        let s1_id = doc.get_element_by_id("s1").unwrap();
        let s2_id = doc.get_element_by_id("s2").unwrap();
        let s3_id = doc.get_element_by_id("s3").unwrap();
        assert!((find_box(&root1, s1_id).unwrap().rect.h - 40.0).abs() < 0.5);
        assert!((find_box(&root1, s2_id).unwrap().rect.y - 40.0).abs() < 0.5);
        assert!((find_box(&root1, s3_id).unwrap().rect.y - 90.0).abs() < 0.5);

        doc.clear_layout_dirty_all();
        let hits_before_r2 = cache.hits();
        let misses_before_r2 = cache.misses();
        let (_root2, h2) = build_layout_ng(
            &doc,
            &styles,
            800.0,
            600.0,
            1.0,
            None,
            &FixedMetrics,
            &imgs,
            &scrolls,
            None,
            Some(&mut cache),
            None,
        );
        assert!(cache.hits() > hits_before_r2, "expected cache hit on clean 2nd pass");
        assert_eq!(cache.misses(), misses_before_r2);
        assert!((h2 - h1).abs() < 0.5);

        doc.set_attr(s1_id, "style", "width:200px; height:120px;");
        css::compute_styles_incremental(
            &mut doc,
            &index,
            false,
            800.0,
            600.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        let hits_before_r3 = cache.hits();
        let misses_before_r3 = cache.misses();
        let (root3, h3) = build_layout_ng(
            &doc,
            &styles,
            800.0,
            600.0,
            1.0,
            None,
            &FixedMetrics,
            &imgs,
            &scrolls,
            None,
            Some(&mut cache),
            None,
        );
        assert!((find_box(&root3, s1_id).unwrap().rect.h - 120.0).abs() < 0.5);
        assert!((find_box(&root3, s2_id).unwrap().rect.y - 120.0).abs() < 0.5);
        assert!((find_box(&root3, s3_id).unwrap().rect.y - 170.0).abs() < 0.5);
        assert!((h3 - 230.0).abs() < 1.0, "h3={h3}");
        assert!(
            cache.hits() >= hits_before_r3 + 2,
            "expected untouched siblings s2 & s3 to hit cache: before={hits_before_r3}, after={}",
            cache.hits()
        );
        assert!(cache.misses() >= misses_before_r3 + 2);

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.hits(), 0);
        assert_eq!(cache.misses(), 0);
    }

    #[test]
    fn phase2b_layout_time_container_query_responds_to_real_container_width() {
        use std::rc::Rc;

        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let mut doc = html::parse_html(
            r#"<body style="margin:0;">
                <div id="narrow" style="width:220px; container-type:inline-size;">
                    <div id="c-narrow" class="card">Hello</div>
                </div>
                <div id="wide" style="width:600px; container-type:inline-size;">
                    <div id="c-wide" class="card">Hello</div>
                </div>
            </body>"#,
        );
        let sheet = Rc::new(css::parse_css(
            r#"
            .card { width: 100px; }
            @container (min-width: 400px) {
                .card { width: 320px; }
            }
            "#,
        ));
        let index = CompiledStyleIndex::build(&[sheet], false, 1000.0, 600.0);
        assert!(index.has_container_rules);
        let mut styles = Vec::new();
        css::compute_styles_incremental(
            &mut doc,
            &index,
            false,
            1000.0,
            600.0,
            None,
            None,
            None,
            MatchState::default(),
            &mut styles,
        );
        let env = LayoutContainerEnv {
            index: &index,
            dark: false,
            vw: 1000.0,
            vh: 600.0,
            match_state: MatchState::default(),
        };
        let imgs = HashMap::new();
        let scrolls = HashMap::new();
        let (root, _) = build_layout_ng(
            &doc,
            &styles,
            1000.0,
            600.0,
            1.0,
            None,
            &FixedMetrics,
            &imgs,
            &scrolls,
            None,
            None,
            Some(&env),
        );

        let c_narrow = find_box(&root, doc.get_element_by_id("c-narrow").unwrap()).unwrap();
        let c_wide = find_box(&root, doc.get_element_by_id("c-wide").unwrap()).unwrap();
        assert!(
            (c_narrow.rect.w - 100.0).abs() < 1.0,
            "expected narrow .card width ~100px, got {}",
            c_narrow.rect.w
        );
        assert!(
            (c_wide.rect.w - 320.0).abs() < 1.0,
            "expected wide .card width ~320px, got {}",
            c_wide.rect.w
        );
    }

    #[test]
    fn phase2b_update_box_scroll_in_place_clamps_without_relayout() {
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let doc = html::parse_html(
            r#"<body style="margin:0;">
                <div id="sc" style="width:200px; height:100px; overflow-y:auto;">
                    <div id="tall" style="width:200px; height:400px;"></div>
                </div>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 600.0, None, None);
        let imgs = HashMap::new();
        let scrolls = HashMap::new();
        let (mut root, _) = build_layout_ng(
            &doc,
            &styles,
            1000.0,
            600.0,
            1.5,
            None,
            &FixedMetrics,
            &imgs,
            &scrolls,
            None,
            None,
            None,
        );
        let sc_id = doc.get_element_by_id("sc").unwrap();
        let tall_id = doc.get_element_by_id("tall").unwrap();

        let expected_max = {
            let sc = find_box(&root, sc_id).unwrap();
            (sc.scroll_content_h - sc.rect.h).max(0.0)
        };
        assert!((expected_max - 450.0).abs() < 1.0, "expected_max={expected_max}");

        let updated = update_box_scroll_in_place(&mut root, sc_id, 0.0, 99999.0);
        assert_eq!(updated, Some((0.0, expected_max)));
        let sc = find_box(&root, sc_id).unwrap();
        assert!((sc.scroll_x - 0.0).abs() < 1e-4);
        assert!((sc.scroll_y - expected_max).abs() < 1e-4);

        assert!(update_box_scroll_in_place(&mut root, tall_id, 0.0, 50.0).is_none());
    }

    #[test]
    fn phase6_inline_align_flex_margins_stretch_and_abs_shift_box() {
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        fn find_text_run<'a>(r: &'a LayoutBox) -> Option<&'a LayoutBox> {
            if matches!(r.kind, BoxKind::TextRun { .. }) {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_text_run(c) {
                    return Some(x);
                }
            }
            None
        }

        let doc = html::parse_html(
            r#"<body style="margin:0;">
                <div style="width:200px;">
                    <span id="narrow" style="display:inline-block; width:44px; font-size:12px; text-align:center;">Search</span>
                    <span id="narrow-tight" style="display:inline-block; width:44px; font-size:14px; text-align:center;">Search</span>
                </div>
                <div id="search-btn" style="display:flex; width:200px;">
                    <span id="sb-icon" style="width:16px; height:16px; margin-right:8px;"></span>
                    <span id="sb-lbl" style="width:44px; height:16px;">Search</span>
                    <span id="sb-kbd" style="width:20px; height:16px; margin-left:auto;">/</span>
                </div>
                <div id="wrap-ib" style="display:inline-block;">
                    <div id="wrap-child" style="width:44px; margin-left:8px;">Sign</div>
                </div>
                <div id="divider" style="height:4px; display:flex; width:240px;">
                    <div id="strip" style="flex:1; display:flex;">
                        <div id="blk1" style="flex:1;"></div>
                        <div id="blk2" style="flex:1;"></div>
                    </div>
                </div>
                <header id="hdr" style="position:relative; width:800px;">
                    <ul style="display:flex; margin:0; padding:0; list-style:none;">
                        <li style="width:200px;">Left</li>
                        <li id="nav-item" style="width:120px; margin-left:auto;">
                            Right
                            <div id="dropdown" style="position:absolute; left:0; width:100%; height:40px;">Menu</div>
                            <div id="rel-wrap" style="position:relative; width:40px; height:20px;">
                                <div id="rel-abs" style="position:absolute; left:10px; top:5px; width:20px; height:10px;"></div>
                            </div>
                        </li>
                    </ul>
                </header>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &HashMap::new());

        let narrow = find_box(&root, doc.get_element_by_id("narrow").unwrap()).unwrap();
        let narrow_tr = find_text_run(narrow).unwrap();
        assert!(narrow_tr.rect.x >= narrow.rect.x, "tr.x={} < span.x={}", narrow_tr.rect.x, narrow.rect.x);
        assert!(
            narrow_tr.rect.x + narrow_tr.rect.w <= narrow.rect.x + narrow.rect.w + 0.1,
            "centered narrow text overflowed right edge: tr=({}..{}), span=({}..{})",
            narrow_tr.rect.x,
            narrow_tr.rect.x + narrow_tr.rect.w,
            narrow.rect.x,
            narrow.rect.x + narrow.rect.w
        );
        assert!(
            ((narrow_tr.rect.x - narrow.rect.x) - 2.2).abs() < 0.2,
            "expected centered dx ~2.2, got {}",
            narrow_tr.rect.x - narrow.rect.x
        );

        let narrow_tight = find_box(&root, doc.get_element_by_id("narrow-tight").unwrap()).unwrap();
        let tight_tr = find_text_run(narrow_tight).unwrap();
        assert!(
            (tight_tr.rect.x - narrow_tight.rect.x).abs() < 0.1,
            "overflowing centered text should start at container left edge, got dx={}",
            tight_tr.rect.x - narrow_tight.rect.x
        );

        let sb_icon = find_box(&root, doc.get_element_by_id("sb-icon").unwrap()).unwrap();
        let sb_lbl = find_box(&root, doc.get_element_by_id("sb-lbl").unwrap()).unwrap();
        let sb_kbd = find_box(&root, doc.get_element_by_id("sb-kbd").unwrap()).unwrap();
        assert!((sb_icon.rect.x - 0.0).abs() < 0.1);
        assert!(
            (sb_lbl.rect.x - (sb_icon.rect.x + sb_icon.rect.w + 8.0)).abs() < 0.1,
            "expected 8px margin-right gap, icon_r={}, lbl_x={}",
            sb_icon.rect.x + sb_icon.rect.w,
            sb_lbl.rect.x
        );
        assert!(
            ((sb_kbd.rect.x + sb_kbd.rect.w) - 200.0).abs() < 0.2,
            "expected margin-left:auto item at right edge 200, got {}..{}",
            sb_kbd.rect.x,
            sb_kbd.rect.x + sb_kbd.rect.w
        );

        let wrap_ib = find_box(&root, doc.get_element_by_id("wrap-ib").unwrap()).unwrap();
        assert!(
            (wrap_ib.rect.w - 52.0).abs() < 0.2,
            "expected shrink-to-fit inline-block width 44+8=52, got {}",
            wrap_ib.rect.w
        );

        let strip = find_box(&root, doc.get_element_by_id("strip").unwrap()).unwrap();
        let blk1 = find_box(&root, doc.get_element_by_id("blk1").unwrap()).unwrap();
        let blk2 = find_box(&root, doc.get_element_by_id("blk2").unwrap()).unwrap();
        assert!((strip.rect.h - 4.0).abs() < 0.05, "strip.h={}", strip.rect.h);
        assert!((blk1.rect.h - 4.0).abs() < 0.05, "blk1.h={}", blk1.rect.h);
        assert!((blk2.rect.h - 4.0).abs() < 0.05, "blk2.h={}", blk2.rect.h);
        assert!((blk1.rect.w - 120.0).abs() < 0.5 && (blk2.rect.w - 120.0).abs() < 0.5);

        let hdr = find_box(&root, doc.get_element_by_id("hdr").unwrap()).unwrap();
        let nav_item = find_box(&root, doc.get_element_by_id("nav-item").unwrap()).unwrap();
        let dd = find_box(&root, doc.get_element_by_id("dropdown").unwrap()).unwrap();
        let rel_wrap = find_box(&root, doc.get_element_by_id("rel-wrap").unwrap()).unwrap();
        let rel_abs = find_box(&root, doc.get_element_by_id("rel-abs").unwrap()).unwrap();
        assert!(nav_item.rect.x > 600.0, "nav_item.x={}", nav_item.rect.x);
        assert!((dd.rect.x - 0.0).abs() < 0.5, "dropdown shifted horizontally: x={}", dd.rect.x);
        assert!((dd.rect.w - 800.0).abs() < 0.5, "dropdown width: w={}", dd.rect.w);
        assert!((dd.rect.y - hdr.rect.y).abs() < 0.5, "dropdown shifted vertically: dd.y={}, hdr.y={}", dd.rect.y, hdr.rect.y);
        assert!(
            (rel_abs.rect.x - (rel_wrap.rect.x + 10.0)).abs() < 0.5
                && (rel_abs.rect.y - (rel_wrap.rect.y + 5.0)).abs() < 0.5,
            "local CB abs child should shift with rel-wrap: rel_wrap=({},{}), rel_abs=({},{})",
            rel_wrap.rect.x,
            rel_wrap.rect.y,
            rel_abs.rect.x,
            rel_abs.rect.y
        );
        assert!(
            max_content_width(&root) <= 800.5,
            "unexpected horizontal overflow: max_content_width={}",
            max_content_width(&root)
        );
    }

    #[test]
    fn phase6b_hidden_slot_and_mdn_named_grid_lines_and_areas() {
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let sheet = css::parse_css(
            r#"
            body { margin: 0; }
            .homepage {
                display: grid;
                width: 1280px;
                grid-template-columns: [extended-full-start] 16px [full-start] 1fr [content-start] minmax(0, 768px) [content-end] 1fr [full-end] 16px [extended-full-end];
            }
            .homepage-header {
                display: grid;
                grid-column: content / extended-full-end;
                grid-template-columns: 3fr 2fr;
                grid-template-areas: "copy mandala" "search mandala";
            }
            .homepage-header__copy { grid-area: copy; height: 80px; }
            .homepage-header__search { grid-area: search; height: 60px; }
            .homepage-header__mandala { grid-area: mandala; }
            .homepage-featured { grid-column: content; height: 40px; }
            .shorthand-grid {
                display: grid;
                width: 300px;
                grid-template: "a b" 40px "c b" 60px / 100px 200px;
            }
            .sh-a { grid-area: a; }
            .sh-b { grid-area: b; }
            .sh-c { grid-area: c; }
            .rep-grid {
                display: grid;
                width: 300px;
                grid-template-columns: repeat(3, [col] 100px);
            }
            .rep-mid { grid-column: col 2 / col 3; height: 20px; }
            "#,
        );

        let doc = html::parse_html(
            r#"<body>
                <div id="dd-host" style="display:block;">
                    <template shadowrootmode="open">
                        <style>slot[name="css-dd"] { display: none; }</style>
                        <slot name="btn"></slot>
                        <slot name="dd" hidden=""></slot>
                        <slot name="css-dd"></slot>
                        <slot name="fb-hidden" hidden=""><span>Hidden Fallback</span></slot>
                        <slot name="override" hidden="" style="display:block;"></slot>
                    </template>
                    <button id="dd-btn" slot="btn">References</button>
                    <div id="dd-menu" slot="dd">Hidden Dropdown</div>
                    <div id="dd-css-menu" slot="css-dd">CSS Hidden Dropdown</div>
                    <div id="dd-override" slot="override">Visible Override</div>
                </div>
                <main class="homepage">
                    <section id="hdr" class="homepage-header">
                        <div id="mandala" class="homepage-header__mandala">Mandala</div>
                        <div id="search" class="homepage-header__search">Search</div>
                        <div id="copy" class="homepage-header__copy">Copy</div>
                    </section>
                    <section id="featured" class="homepage-featured">Featured</section>
                </main>
                <div class="shorthand-grid">
                    <div id="sh-c" class="sh-c">C</div>
                    <div id="sh-b" class="sh-b">B</div>
                    <div id="sh-a" class="sh-a">A</div>
                </div>
                <div class="rep-grid">
                    <div id="rep-mid" class="rep-mid">Mid</div>
                </div>
            </body>"#,
        );

        let styles = css::compute_styles(&doc, &[sheet], false, 1280.0, 800.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1280.0, 800.0, 1.0, None, &FixedMetrics, &HashMap::new());

        fn contains_text(r: &LayoutBox, needle: &str) -> bool {
            if let BoxKind::TextRun { text, .. } = &r.kind {
                if text.contains(needle) {
                    return true;
                }
            }
            r.children.iter().any(|c| contains_text(c, needle))
        }

        let dd_btn = doc.get_element_by_id("dd-btn").unwrap();
        let dd_menu = doc.get_element_by_id("dd-menu").unwrap();
        let dd_css_menu = doc.get_element_by_id("dd-css-menu").unwrap();
        let dd_override = doc.get_element_by_id("dd-override").unwrap();
        assert!(find_box(&root, dd_btn).is_some(), "visible slot child must render");
        assert!(find_box(&root, dd_menu).is_none(), "hidden slot must not render assigned light-DOM child");
        assert!(find_box(&root, dd_css_menu).is_none(), "display:none slot must not render assigned child");
        assert!(!contains_text(&root, "Hidden Fallback"), "hidden slot must not render fallback children");
        assert!(find_box(&root, dd_override).is_some(), "author display override on hidden slot must render");

        let hdr = find_box(&root, doc.get_element_by_id("hdr").unwrap()).unwrap();
        assert!((hdr.rect.x - 256.0).abs() < 0.5, "expected header x=256, got {}", hdr.rect.x);
        assert!((hdr.rect.w - 1024.0).abs() < 0.5, "expected header w=1024, got {}", hdr.rect.w);

        let copy = find_box(&root, doc.get_element_by_id("copy").unwrap()).unwrap();
        let search = find_box(&root, doc.get_element_by_id("search").unwrap()).unwrap();
        let mandala = find_box(&root, doc.get_element_by_id("mandala").unwrap()).unwrap();
        assert!((copy.rect.x - 256.0).abs() < 0.5, "copy.x={}", copy.rect.x);
        assert!((copy.rect.w - 614.4).abs() < 0.5, "copy.w={}", copy.rect.w);
        assert!((copy.rect.y - hdr.rect.y).abs() < 0.5, "copy.y={}, hdr.y={}", copy.rect.y, hdr.rect.y);
        assert!((search.rect.x - 256.0).abs() < 0.5, "search.x={}", search.rect.x);
        assert!((search.rect.y - (hdr.rect.y + 80.0)).abs() < 0.5, "search.y={}, expected {}", search.rect.y, hdr.rect.y + 80.0);
        assert!((mandala.rect.x - 870.4).abs() < 0.5, "mandala.x={}", mandala.rect.x);
        assert!((mandala.rect.w - 409.6).abs() < 0.5, "mandala.w={}", mandala.rect.w);
        assert!((mandala.rect.y - hdr.rect.y).abs() < 0.5, "mandala.y={}", mandala.rect.y);
        assert!((mandala.rect.h - 140.0).abs() < 0.5, "mandala.h={}", mandala.rect.h);

        let featured = find_box(&root, doc.get_element_by_id("featured").unwrap()).unwrap();
        assert!((featured.rect.x - 256.0).abs() < 0.5, "featured.x={}", featured.rect.x);
        assert!((featured.rect.w - 768.0).abs() < 0.5, "featured.w={}", featured.rect.w);
        assert!(featured.rect.y >= hdr.rect.y + 139.5, "featured.y={}, hdr.y={}", featured.rect.y, hdr.rect.y);

        let sh_a = find_box(&root, doc.get_element_by_id("sh-a").unwrap()).unwrap();
        let sh_b = find_box(&root, doc.get_element_by_id("sh-b").unwrap()).unwrap();
        let sh_c = find_box(&root, doc.get_element_by_id("sh-c").unwrap()).unwrap();
        assert!((sh_a.rect.w - 100.0).abs() < 0.5 && (sh_a.rect.h - 40.0).abs() < 0.5);
        assert!((sh_c.rect.y - (sh_a.rect.y + 40.0)).abs() < 0.5 && (sh_c.rect.h - 60.0).abs() < 0.5);
        assert!((sh_b.rect.x - 100.0).abs() < 0.5 && (sh_b.rect.w - 200.0).abs() < 0.5 && (sh_b.rect.h - 100.0).abs() < 0.5);

        let rep_mid = find_box(&root, doc.get_element_by_id("rep-mid").unwrap()).unwrap();
        assert!((rep_mid.rect.x - 100.0).abs() < 0.5 && (rep_mid.rect.w - 100.0).abs() < 0.5);
    }

    #[test]
    fn phase7b_grid_intrinsic_tracks_flex_pseudo_text_wrap_inline_gap_and_auto_table() {
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let sheet = css::parse_css(
            r#"
            body { margin: 0; }
            .g-intr {
                display: grid;
                width: 600px;
                grid-template-columns: min-content 1fr max-content;
            }
            .g-auto {
                display: grid;
                width: 500px;
                grid-template-columns: auto 1fr;
            }
            .g-center {
                display: grid;
                width: 400px;
                grid-template-columns: 1fr;
                justify-items: center;
            }
            .flex-icon {
                display: flex;
                gap: 6px;
            }
            .flex-icon::before {
                content: "";
                display: block;
                width: 20px;
                height: 20px;
            }
            .flex-wrap-text {
                display: flex;
                width: 140px;
            }
            .flex-nowrap {
                display: flex;
                width: 220px;
            }
            .nw-item {
                white-space: nowrap;
            }
            .shrink-item {
                width: 200px;
            }
            "#,
        );
        let doc = html::parse_html(
            r#"<body>
                <div class="g-intr">
                    <div id="gi-min">Alpha Beta</div>
                    <div id="gi-mid">Mid</div>
                    <div id="gi-max">One Two Three</div>
                </div>
                <div class="g-auto">
                    <div id="ga-icon" class="flex-icon"><span>Hi</span></div>
                    <div id="ga-main">Main</div>
                </div>
                <div class="g-center">
                    <div id="gc-child">Centered</div>
                </div>
                <div id="fwt" class="flex-wrap-text">Long unwrapped flex text item that must wrap cleanly across lines</div>
                <div class="flex-nowrap">
                    <div id="nw" class="nw-item">KeepTogether</div>
                    <div id="sh" class="shrink-item">Shrinkable sibling text</div>
                </div>
                <p id="inl"><span id="s1" style="margin-left:16px;padding-left:4px;padding-right:6px;margin-right:10px;">Hi</span><span id="s2">Go</span></p>
                <center id="ctr">
                    <table id="t85" width="85%" cellpadding="0">
                        <tr>
                            <td id="tc-num" width="16">1.</td>
                            <td id="tc-title">A substantially longer article headline that should claim most of the table width</td>
                            <td id="tc-pts">5pts</td>
                        </tr>
                    </table>
                    <table id="tauto" cellpadding="0">
                        <tr>
                            <td id="ta1">AB</td>
                            <td id="ta2">CD</td>
                        </tr>
                    </table>
                </center>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[sheet.clone()], false, 1000.0, 800.0, None, None);
        let pseudos = css::compute_pseudo_styles(&doc, &[sheet], false, 1000.0, 800.0, None, None, &styles);
        let (root, _) = build_layout_ext(
            &doc,
            &styles,
            1000.0,
            800.0,
            1.0,
            None,
            &FixedMetrics,
            &HashMap::new(),
            &HashMap::new(),
            Some(&pseudos),
        );

        let gi_min = find_box(&root, doc.get_element_by_id("gi-min").unwrap()).unwrap();
        let gi_mid = find_box(&root, doc.get_element_by_id("gi-mid").unwrap()).unwrap();
        let gi_max = find_box(&root, doc.get_element_by_id("gi-max").unwrap()).unwrap();
        assert!((gi_min.rect.w - 44.0).abs() < 1.0, "min-content col should be 44px ('Alpha'), got {}", gi_min.rect.w);
        assert!((gi_max.rect.w - 114.4).abs() < 1.0, "max-content col should be 114.4px ('One Two Three'), got {}", gi_max.rect.w);
        assert!((gi_mid.rect.w - 441.6).abs() < 1.0, "1fr col should get 600-44-114.4=441.6px, got {}", gi_mid.rect.w);

        let ga_icon = find_box(&root, doc.get_element_by_id("ga-icon").unwrap()).unwrap();
        let ga_main = find_box(&root, doc.get_element_by_id("ga-main").unwrap()).unwrap();
        assert!((ga_icon.rect.w - 43.6).abs() < 1.0, "auto col with flex ::before (20+6+17.6=43.6) got {}", ga_icon.rect.w);
        assert!((ga_main.rect.w - 456.4).abs() < 1.0, "1fr col should get 500-43.6=456.4, got {}", ga_main.rect.w);
        assert!((ga_icon.children[0].rect.w - 20.0).abs() < 0.5, "::before pseudo must be 20px wide, got {}", ga_icon.children[0].rect.w);

        let gc_child = find_box(&root, doc.get_element_by_id("gc-child").unwrap()).unwrap();
        assert!((gc_child.rect.w - 70.4).abs() < 1.0, "justify-items:center child must shrink-to-fit 70.4px, got {}", gc_child.rect.w);
        assert!((gc_child.rect.x - 164.8).abs() < 1.0, "justify-items:center child must center at x=164.8, got {}", gc_child.rect.x);

        let fwt = find_box(&root, doc.get_element_by_id("fwt").unwrap()).unwrap();
        assert_eq!(fwt.children.len(), 1);
        assert!(matches!(fwt.children[0].kind, BoxKind::Container), "overflowing FlexItem::Text must wrap into Container");
        assert!((fwt.children[0].rect.w - 140.0).abs() < 1.0, "wrapped FlexItem::Text width={}, expected 140", fwt.children[0].rect.w);
        assert!(fwt.children[0].children.len() > 1, "wrapped FlexItem::Text must produce multiple line runs");
        assert!(fwt.children[0].rect.h > 30.0, "wrapped FlexItem::Text height={} must exceed single line", fwt.children[0].rect.h);

        let nw = find_box(&root, doc.get_element_by_id("nw").unwrap()).unwrap();
        let sh = find_box(&root, doc.get_element_by_id("sh").unwrap()).unwrap();
        assert!((nw.rect.w - 105.6).abs() < 1.0, "nowrap flex item must hold 105.6px floor, got {}", nw.rect.w);
        assert!(sh.rect.x >= nw.rect.x + nw.rect.w - 0.5, "sibling must not overlap nowrap item");

        let inl = find_box(&root, doc.get_element_by_id("inl").unwrap()).unwrap();
        let run_hi = inl.children.iter().find(|c| matches!(&c.kind, BoxKind::TextRun { text, .. } if text == "Hi")).unwrap();
        let run_go = inl.children.iter().find(|c| matches!(&c.kind, BoxKind::TextRun { text, .. } if text == "Go")).unwrap();
        assert!((run_hi.rect.x - 20.0).abs() < 0.5, "inline start edge 16+4=20, got {}", run_hi.rect.x);
        assert!((run_go.rect.x - (run_hi.rect.x + run_hi.rect.w + 16.0)).abs() < 0.5, "inline end edge 6+10=16, got delta {}", run_go.rect.x - (run_hi.rect.x + run_hi.rect.w));

        let t85 = find_box(&root, doc.get_element_by_id("t85").unwrap()).unwrap();
        assert!((t85.rect.w - 850.0).abs() < 1.0, "85% table width expected 850, got {}", t85.rect.w);
        assert!((t85.rect.x - 75.0).abs() < 1.0, "<center> must horizontally center 85% table at x=75, got {}", t85.rect.x);
        let tc_num = find_box(&root, doc.get_element_by_id("tc-num").unwrap()).unwrap();
        let tc_title = find_box(&root, doc.get_element_by_id("tc-title").unwrap()).unwrap();
        let tc_pts = find_box(&root, doc.get_element_by_id("tc-pts").unwrap()).unwrap();
        assert!((tc_num.rect.w - 16.0).abs() < 0.5, "narrow 16px td must stay 16px without 24px floor, got {}", tc_num.rect.w);
        assert!(tc_title.rect.w > tc_pts.rect.w * 4.0, "content-based table sizing must give title col ({}) >> pts col ({})", tc_title.rect.w, tc_pts.rect.w);

        let tauto = find_box(&root, doc.get_element_by_id("tauto").unwrap()).unwrap();
        assert!((tauto.rect.w - 35.2).abs() < 1.0, "auto table must shrink-to-fit 35.2px, got {}", tauto.rect.w);
        assert!((tauto.rect.x - 482.4).abs() < 1.0, "<center> must center shrink-to-fit auto table at x=482.4, got {}", tauto.rect.x);
    }

    #[test]
    fn phase8_col_flex_relayout_svg_intrinsic_pct_sticky_float_and_textrun_coalesce() {
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let mut doc = html::parse_html(
            r#"<body style="margin:0;">
                <div id="col-grow" style="display:flex; flex-direction:column; width:300px; height:400px;">
                    <div style="height:60px;">Top</div>
                    <div id="drawer" style="flex:1; flex-basis:1e-9px; display:flex; flex-direction:column; overflow-y:auto;">
                        <div id="drawer-inner" style="flex:1; flex-basis:1e-9px;">Inner</div>
                    </div>
                </div>
                <div id="col-shrink" style="display:flex; flex-direction:column; width:300px; height:200px;">
                    <div style="height:100px; flex-shrink:0;">Fixed</div>
                    <div id="sh-outer" style="height:300px; flex-shrink:1; display:flex; flex-direction:column;">
                        <div id="sh-inner" style="flex:1; flex-basis:0px;">ShrinkInner</div>
                    </div>
                </div>
                <div style="display:flex; width:1000px;">
                    <div id="svg-wrap" style="flex:0 0 auto;">
                        <svg id="pct-svg" width="24" height="24" style="display:block; width:100%; height:100%;"><rect width="24" height="24"/></svg>
                    </div>
                    <div style="flex:1;">Main</div>
                </div>
                <div id="mask-el" style="width:20px; height:20px; mask-image:url(/a.svg);"></div>
                <svg id="dyn-svg" width="24" height="24" style="display:block; color:#112233;"><path id="dyn-path" d="M0 0" fill="currentColor"/></svg>
                <svg id="ex-svg" width="9.45ex" height="2.34ex" viewBox="0 -791 4071 1008" style="display:block; font-size:16px;"><path d="M0 0"/></svg>
                <div style="display:grid; grid-template-columns:200px 1fr; width:800px;">
                    <aside id="g-side">
                        <div id="g-wrap">
                            <nav id="g-stk" style="position:sticky; top:10px; height:50px;">TOC</nav>
                        </div>
                    </aside>
                    <main style="height:600px;">Tall</main>
                </div>
                <div style="display:flex; width:600px;">
                    <aside id="f-side" style="width:150px;">
                        <div id="f-stk" style="position:sticky; top:0px; height:40px;">Nav</div>
                    </aside>
                    <div style="flex:1; height:500px;">Body</div>
                </div>
                <table style="width:400px;">
                    <tr>
                        <td id="t-side"><div id="t-stk" style="position:sticky; top:0px; height:30px;">Side</div></td>
                        <td><div style="height:400px;">Content</div></td>
                    </tr>
                </table>
                <div id="fl-box" style="width:500px; font-size:16px;">
                    <div id="fl-r1" style="float:right; width:120px; height:40px; margin:0 10px 8px 20px;">R1</div>
                    <div id="fl-r2" style="float:right; clear:right; height:30px; margin:0 10px 0 20px;">AutoBox</div>
                    Word1 Word2 Word3 Word4 Word5 Word6 Word7 Word8 Word9 Word10 Word11 Word12 Word13 Word14 Word15 Word16 Word17 Word18 Word19 Word20 Word21 Word22 Word23 Word24 Word25 Word26 Word27 Word28 Word29 Word30 Word31 Word32 Word33 Word34 Word35
                </div>
                <p id="coal" style="width:500px;">One two three four five</p>
            </body>"#,
        );

        let styles = css::compute_styles(&doc, &[], false, 1000.0, 800.0, None, None);
        let (mut root, _) = build_layout(&doc, &styles, 1000.0, 800.0, 1.0, None, &FixedMetrics, &HashMap::new());

        let drawer = find_box(&root, doc.get_element_by_id("drawer").unwrap()).unwrap();
        let drawer_inner = find_box(&root, doc.get_element_by_id("drawer-inner").unwrap()).unwrap();
        assert!((drawer.rect.h - 340.0).abs() < 1.0, "drawer grow height={}", drawer.rect.h);
        assert!((drawer_inner.rect.h - 340.0).abs() < 1.0, "nested flex:1 must re-layout to 340px, got {}", drawer_inner.rect.h);

        let sh_outer = find_box(&root, doc.get_element_by_id("sh-outer").unwrap()).unwrap();
        let sh_inner = find_box(&root, doc.get_element_by_id("sh-inner").unwrap()).unwrap();
        assert!((sh_outer.rect.h - 100.0).abs() < 1.0, "sh-outer shrink height={}", sh_outer.rect.h);
        assert!((sh_inner.rect.h - 100.0).abs() < 1.0, "nested flex:1 must re-layout on shrink to 100px, got {}", sh_inner.rect.h);

        let svg_wrap = find_box(&root, doc.get_element_by_id("svg-wrap").unwrap()).unwrap();
        let pct_svg = find_box(&root, doc.get_element_by_id("pct-svg").unwrap()).unwrap();
        assert!((svg_wrap.rect.w - 24.0).abs() < 0.5, "svg-wrap intrinsic width should be 24px, got {}", svg_wrap.rect.w);
        assert!((pct_svg.rect.w - 24.0).abs() < 0.5, "pct-svg width should be 24px, got {}", pct_svg.rect.w);

        let ex_svg = find_box(&root, doc.get_element_by_id("ex-svg").unwrap()).unwrap();
        assert!((ex_svg.rect.w - 75.6).abs() < 0.5, "9.45ex at 16px should be 75.6px, got {}", ex_svg.rect.w);
        assert!((ex_svg.rect.h - 18.72).abs() < 0.5, "2.34ex at 16px should be 18.72px, got {}", ex_svg.rect.h);

        let g_side = find_box(&root, doc.get_element_by_id("g-side").unwrap()).unwrap();
        let g_stk = find_box(&root, doc.get_element_by_id("g-stk").unwrap()).unwrap();
        assert!((g_stk.sticky_bounds.unwrap().h - 600.0).abs() < 1.0, "grid stretched sticky bounds={:?}", g_stk.sticky_bounds);
        assert!(analyze_cached_box(g_side).unwrap().0, "subtree containing sticky descendant must be origin_dependent");

        let f_stk = find_box(&root, doc.get_element_by_id("f-stk").unwrap()).unwrap();
        assert!((f_stk.sticky_bounds.unwrap().h - 500.0).abs() < 1.0, "flex stretched sticky bounds={:?}", f_stk.sticky_bounds);

        let t_stk = find_box(&root, doc.get_element_by_id("t-stk").unwrap()).unwrap();
        assert!(t_stk.sticky_bounds.unwrap().h >= 390.0, "table stretched sticky bounds={:?}", t_stk.sticky_bounds);

        let fl_box = find_box(&root, doc.get_element_by_id("fl-box").unwrap()).unwrap();
        let fl_r1 = find_box(&root, doc.get_element_by_id("fl-r1").unwrap()).unwrap();
        let fl_r2 = find_box(&root, doc.get_element_by_id("fl-r2").unwrap()).unwrap();
        assert!((fl_r1.rect.x - 370.0).abs() < 0.5, "fl-r1 x={}", fl_r1.rect.x);
        assert!((fl_r2.rect.w - 61.6).abs() < 1.0, "auto-width float should shrink-to-fit 61.6px, got {}", fl_r2.rect.w);
        assert!((fl_r2.rect.y - (fl_box.rect.y + 48.0)).abs() < 0.5, "clear:right float must stack below r1+mb=48, got delta {}", fl_r2.rect.y - fl_box.rect.y);
        assert!((fl_r2.rect.x - 428.4).abs() < 1.0, "fl-r2 x={} (right margin gutter)", fl_r2.rect.x);
        let top_line_max_r = fl_box
            .children
            .iter()
            .filter(|c| matches!(c.kind, BoxKind::TextRun { .. }) && c.rect.y < fl_box.rect.y + 40.0)
            .map(|c| c.rect.x + c.rect.w)
            .fold(0.0f32, f32::max);
        let below_line_max_r = fl_box
            .children
            .iter()
            .filter(|c| matches!(c.kind, BoxKind::TextRun { .. }) && c.rect.y >= fl_box.rect.y + 78.0)
            .map(|c| c.rect.x + c.rect.w)
            .fold(0.0f32, f32::max);
        assert!(top_line_max_r > 0.0 && top_line_max_r <= 350.5, "top line beside float must stay left of margin gutter 350, got {}", top_line_max_r);
        assert!(below_line_max_r > 410.0, "line below floats must expand to full 500px width, got {}", below_line_max_r);

        let coal = find_box(&root, doc.get_element_by_id("coal").unwrap()).unwrap();
        assert_eq!(coal.children.len(), 1, "same-line contiguous TextRuns should coalesce into 1 run");
        assert!(matches!(&coal.children[0].kind, BoxKind::TextRun { text, .. } if text == "One two three four five"));
        assert!((coal.children[0].rect.w - 202.4).abs() < 1.0, "coalesced run width={}", coal.children[0].rect.w);

        let mask_id = doc.get_element_by_id("mask-el").unwrap();
        let dyn_svg_id = doc.get_element_by_id("dyn-svg").unwrap();
        let dyn_path_id = doc.get_element_by_id("dyn-path").unwrap();
        let mask_before = find_box(&root, mask_id).unwrap();
        assert_eq!(mask_before.style.mask_image(), Some("/a.svg"));
        let svg_before = find_box(&root, dyn_svg_id).unwrap();
        assert!(matches!(&svg_before.kind, BoxKind::Svg { xml, .. } if xml.contains("M0 0") && xml.contains("#112233")));

        for n in &mut doc.nodes {
            n.dirty = 0;
        }
        doc.set_attr(mask_id, "style", "width:20px; height:20px; mask-image:url(/b.svg);");
        doc.mark_paint_dirty(mask_id);
        doc.set_attr(dyn_path_id, "d", "M1 2 L9 9");
        doc.mark_paint_dirty(dyn_path_id);
        let styles2 = css::compute_styles(&doc, &[], false, 1000.0, 800.0, None, None);
        update_paint_styles_in_place(&mut root, &doc, &styles2, 1.0);

        let mask_after = find_box(&root, mask_id).unwrap();
        assert!(mask_after.style.has_mask_image);
        assert_eq!(mask_after.style.mask_image(), Some("/b.svg"));
        let svg_after = find_box(&root, dyn_svg_id).unwrap();
        assert!(
            matches!(&svg_after.kind, BoxKind::Svg { xml, .. } if xml.contains("M1 2 L9 9")),
            "mutated SVG descendant must re-serialize XML in update_paint_styles_in_place"
        );

        doc.set_attr(dyn_svg_id, "style", "display:block; color:#abcdef;");
        for n in &mut doc.nodes {
            n.dirty = 0;
        }
        let styles3 = css::compute_styles(&doc, &[], false, 1000.0, 800.0, None, None);
        update_paint_styles_in_place(&mut root, &doc, &styles3, 1.0);
        let svg_recolored = find_box(&root, dyn_svg_id).unwrap();
        assert!(
            matches!(&svg_recolored.kind, BoxKind::Svg { xml, .. } if xml.contains("#abcdef")),
            "re-styled SVG color must re-serialize XML in update_paint_styles_in_place"
        );
    }

    #[test]
    fn phase9_flex_min_inline_flex_grid_svg_h_button_center_clip_clamp_table_and_cache() {
        fn find_box<'a>(r: &'a LayoutBox, nid: NodeId) -> Option<&'a LayoutBox> {
            if r.node == nid {
                return Some(r);
            }
            for c in &r.children {
                if let Some(x) = find_box(c, nid) {
                    return Some(x);
                }
            }
            None
        }

        let doc = html::parse_html(
            r#"<body style="margin:0;">
                <div id="fx-icon-row" style="display:flex; width:120px;">
                    <div id="fx-icon" style="width:24px; height:24px;"><svg width="24" height="24"></svg></div>
                    <div id="fx-lbl" style="white-space:nowrap;">VeryLongUnwrappedLabelText</div>
                </div>
                <div id="inline-row" style="width:400px;">
                    <div id="ifx1" style="display:inline-flex; gap:4px;"><span>A</span><span>B</span></div>
                    <div id="ifx2" style="display:inline-flex;"><span>C</span></div>
                    <div id="igr1" style="display:inline-grid; grid-template-columns:30px 40px; gap:10px;">
                        <div>1</div><div>2</div>
                    </div>
                </div>
                <div id="svg-h-wrap" style="width:200px; height:32px;">
                    <svg id="svg-pct-h" viewBox="0 0 24 24" style="height:100%;"></svg>
                </div>
                <button id="icon-btn" style="width:48px; height:48px; padding:0; border:0;">
                    <div id="btn-inner" style="width:24px; height:24px;"></div>
                </button>
                <div id="fx-maxw" style="display:flex; width:200px;">
                    <div id="fx-maxw-item" style="max-width:80%; width:200px; height:20px;">Item</div>
                </div>
                <div id="col-fx" style="display:flex; flex-direction:column; width:300px;">
                    <div id="col-m" style="margin:6px 20px 10px 20px; height:20px;">Margined</div>
                    <div id="col-max" style="max-width:180px; height:20px;">Capped</div>
                    <div id="col-center" style="width:180px; margin:0 auto; height:20px;">Centered</div>
                </div>
                <div id="sp-inline" style="display:inline-block;"><span>Hello</span> <span>World</span></div>
                <div id="narrow-wrap" style="width:30px; font-size:16px;">A B C</div>
                <div id="clamp-box" style="width:100px; font-size:16px; display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:2; overflow:hidden;">Alpha Beta Gamma Delta Epsilon Zeta</div>
                <div id="clamp-std" style="width:100px; font-size:16px; line-clamp:1;">Alpha Beta Gamma Delta</div>
                <table id="t-sep" style="border-spacing:4px 6px;">
                    <tr>
                        <td id="ts1" style="width:40px; height:20px; padding:0;">A</td>
                        <td id="ts2" style="width:50px; height:20px; padding:0;">B</td>
                    </tr>
                    <tr>
                        <td id="ts3" style="height:20px; padding:0;">C</td>
                        <td id="ts4" style="height:20px; padding:0;">D</td>
                    </tr>
                </table>
                <table id="t-col" style="border-collapse:collapse;">
                    <tr>
                        <td id="tc1" style="border:1px solid #aaa; padding:0;">A</td>
                        <td id="tc2" style="border:3px solid #f00; padding:0;">B</td>
                    </tr>
                    <tr>
                        <td id="tc3" style="border:1px solid #aaa; padding:0;">C</td>
                        <td id="tc4" style="border:1px solid #aaa; padding:0;">D</td>
                    </tr>
                </table>
                <div id="flt-cb" style="position:relative; margin-top:40px; width:200px; height:80px; filter:blur(2px);">
                    <div id="flt-fixed" style="position:fixed; top:10px; left:15px; width:30px; height:20px;">F</div>
                </div>
                <div style="width:400px;">
                    <div id="ifx-col" style="display:inline-flex; flex-direction:column; gap:4px 20px;">
                        <span style="display:inline-block; width:40px; margin:0 15px;">A</span>
                        <span style="display:inline-flex;"><span>Hi</span><span>There</span></span>
                        <span>Mid</span>
                    </div>
                    <div id="ifx-col-spans" style="display:inline-flex; flex-direction:column;">
                        <span>Alpha</span>
                        <span>BetaGamma</span>
                    </div>
                </div>
            </body>"#,
        );
        let styles = css::compute_styles(&doc, &[], false, 1000.0, 800.0, None, None);
        let mut cache = LayoutCache::new();
        let (root, _) = build_layout_ng(
            &doc,
            &styles,
            1000.0,
            800.0,
            1.0,
            None,
            &FixedMetrics,
            &HashMap::new(),
            &HashMap::new(),
            None,
            Some(&mut cache),
            None,
        );

        let fx_icon = find_box(&root, doc.get_element_by_id("fx-icon").unwrap()).unwrap();
        assert!((fx_icon.rect.w - 24.0).abs() < 0.5, "flex icon must hold 24px auto min width, got {}", fx_icon.rect.w);

        let ifx1 = find_box(&root, doc.get_element_by_id("ifx1").unwrap()).unwrap();
        let ifx2 = find_box(&root, doc.get_element_by_id("ifx2").unwrap()).unwrap();
        let igr1 = find_box(&root, doc.get_element_by_id("igr1").unwrap()).unwrap();
        assert!((ifx1.rect.y - ifx2.rect.y).abs() < 2.0, "inline-flex items must sit on same line");
        assert!(ifx2.rect.x > ifx1.rect.x + ifx1.rect.w - 0.5);
        assert!(ifx1.rect.w < 50.0, "inline-flex must shrink-to-fit, got {}", ifx1.rect.w);
        assert!((igr1.rect.w - 80.0).abs() < 1.0, "inline-grid must shrink-to-fit 30+40+10=80, got {}", igr1.rect.w);

        let svg_pct_h = find_box(&root, doc.get_element_by_id("svg-pct-h").unwrap()).unwrap();
        assert!((svg_pct_h.rect.h - 32.0).abs() < 0.5, "inline svg height:100% must resolve to 32px, got {}", svg_pct_h.rect.h);
        assert!((svg_pct_h.rect.w - 32.0).abs() < 0.5, "inline svg aspect ratio width expected 32px, got {}", svg_pct_h.rect.w);

        let icon_btn = find_box(&root, doc.get_element_by_id("icon-btn").unwrap()).unwrap();
        let btn_inner = find_box(&root, doc.get_element_by_id("btn-inner").unwrap()).unwrap();
        assert!(((btn_inner.rect.x - icon_btn.rect.x) - 12.0).abs() < 0.5, "button block child must center horizontally");
        assert!(((btn_inner.rect.y - icon_btn.rect.y) - 12.0).abs() < 0.5, "button child must center vertically");

        let fx_maxw_item = find_box(&root, doc.get_element_by_id("fx-maxw-item").unwrap()).unwrap();
        assert!((fx_maxw_item.rect.w - 160.0).abs() < 0.5, "max-width:80% must not apply twice, got {}", fx_maxw_item.rect.w);

        let col_fx = find_box(&root, doc.get_element_by_id("col-fx").unwrap()).unwrap();
        let col_m = find_box(&root, doc.get_element_by_id("col-m").unwrap()).unwrap();
        let col_max = find_box(&root, doc.get_element_by_id("col-max").unwrap()).unwrap();
        let col_center = find_box(&root, doc.get_element_by_id("col-center").unwrap()).unwrap();
        assert!((col_m.rect.w - 260.0).abs() < 0.5, "column-flex stretch must subtract horizontal margins, got {}", col_m.rect.w);
        assert!(((col_m.rect.x - col_fx.rect.x) - 20.0).abs() < 0.5, "column-flex left margin expected 20, got {}", col_m.rect.x - col_fx.rect.x);
        assert!(((col_m.rect.y - col_fx.rect.y) - 6.0).abs() < 0.5, "column-flex top margin expected 6");
        assert!((col_max.rect.w - 180.0).abs() < 0.5, "column-flex must respect max-width:180px, got {}", col_max.rect.w);
        assert!(((col_max.rect.y - (col_m.rect.y + col_m.rect.h)) - 10.0).abs() < 0.5, "column-flex bottom margin expected 10");
        assert!((col_center.rect.w - 180.0).abs() < 0.5, "column-flex explicit width expected 180, got {}", col_center.rect.w);
        assert!(((col_center.rect.x - col_fx.rect.x) - 60.0).abs() < 0.5, "column-flex margin:0 auto must center at 60, got {}", col_center.rect.x - col_fx.rect.x);

        let sp_inline = find_box(&root, doc.get_element_by_id("sp-inline").unwrap()).unwrap();
        assert!(sp_inline.rect.w >= 11.0 * 16.0 * 0.55 - 0.5, "inline sibling space must be preserved in intrinsic width, got {}", sp_inline.rect.w);

        let narrow_wrap = find_box(&root, doc.get_element_by_id("narrow-wrap").unwrap()).unwrap();
        assert!(narrow_wrap.children.len() >= 2, "30px container must wrap without 60px floor, got {} runs", narrow_wrap.children.len());

        let clamp_box = find_box(&root, doc.get_element_by_id("clamp-box").unwrap()).unwrap();
        assert_eq!(clamp_box.children.len(), 2, "2-line clamp must emit exactly 2 lines");
        let last_run = &clamp_box.children[1];
        assert!(matches!(&last_run.kind, BoxKind::TextRun { text, .. } if text.ends_with('…')), "clamped line must end with ellipsis: {:?}", last_run.kind);
        assert!(last_run.rect.x + last_run.rect.w <= clamp_box.rect.x + 100.5, "ellipsis line must fit within max width");

        let clamp_std = find_box(&root, doc.get_element_by_id("clamp-std").unwrap()).unwrap();
        assert_eq!(clamp_std.children.len(), 1, "standard line-clamp:1 must emit 1 line");
        assert!(matches!(&clamp_std.children[0].kind, BoxKind::TextRun { text, .. } if text.ends_with('…')));

        let ts1 = find_box(&root, doc.get_element_by_id("ts1").unwrap()).unwrap();
        let ts2 = find_box(&root, doc.get_element_by_id("ts2").unwrap()).unwrap();
        let ts3 = find_box(&root, doc.get_element_by_id("ts3").unwrap()).unwrap();
        assert!((ts2.rect.x - (ts1.rect.x + ts1.rect.w) - 4.0).abs() < 0.5, "horizontal border-spacing expected 4px");
        assert!((ts3.rect.y - (ts1.rect.y + ts1.rect.h) - 6.0).abs() < 0.5, "vertical border-spacing expected 6px");

        let tc1 = find_box(&root, doc.get_element_by_id("tc1").unwrap()).unwrap();
        let tc2 = find_box(&root, doc.get_element_by_id("tc2").unwrap()).unwrap();
        let tc3 = find_box(&root, doc.get_element_by_id("tc3").unwrap()).unwrap();
        let tc4 = find_box(&root, doc.get_element_by_id("tc4").unwrap()).unwrap();
        assert!((tc1.style.border_width.right).abs() < 1e-4, "losing 1px right border must collapse against 3px left border");
        assert!((tc2.style.border_width.left - 3.0).abs() < 1e-4, "winning 3px left border must remain");
        assert!((tc3.style.border_width.top).abs() < 1e-4, "collapsed bottom-row top border must be suppressed");
        assert!((tc4.style.border_width.left).abs() < 1e-4 && (tc4.style.border_width.top).abs() < 1e-4);

        let flt_cb = find_box(&root, doc.get_element_by_id("flt-cb").unwrap()).unwrap();
        let flt_fixed = find_box(&root, doc.get_element_by_id("flt-fixed").unwrap()).unwrap();
        assert!((flt_fixed.rect.x - (flt_cb.rect.x + 15.0)).abs() < 0.5, "filter element must establish fixed CB");
        assert!((flt_fixed.rect.y - (flt_cb.rect.y + 10.0)).abs() < 0.5, "filter element must establish fixed CB y");

        let ifx_col = find_box(&root, doc.get_element_by_id("ifx-col").unwrap()).unwrap();
        let ifx_col_spans = find_box(&root, doc.get_element_by_id("ifx-col-spans").unwrap()).unwrap();
        assert!(
            (ifx_col.rect.w - 70.0).abs() < 0.5,
            "column inline-flex must take max child width+margin (70), got {}",
            ifx_col.rect.w
        );
        assert!(
            (ifx_col_spans.rect.w - 79.2).abs() < 0.5,
            "column inline-flex with inline spans must take max (79.2), got {}",
            ifx_col_spans.rect.w
        );

        cache.clear_and_shrink();
        assert!(cache.is_empty());
    }

    #[test]
    fn phase9_white_space_pre_wrap_and_pre_line_wrapping() {
        fn find_box<'a>(b: &'a LayoutBox, id: NodeId) -> Option<&'a LayoutBox> {
            if b.node == id {
                return Some(b);
            }
            for ch in &b.children {
                if let Some(found) = find_box(ch, id) {
                    return Some(found);
                }
            }
            None
        }
        let doc = html::parse_html(
            "<body style=\"margin:0;\">\
                <div id=\"pw-wrap\" style=\"width:565px; font-size:16px; white-space:pre-wrap; text-align:center;\">Hãy bắt đầu xem video để giúp chúng tôi tạo trang đề xuất những video mà bạn có thể yêu thích.</div>\
                <div id=\"pw-pres\" style=\"width:400px; font-size:16px; white-space:pre-wrap;\">  Indented   words\n  Second line</div>\
                <div id=\"pre-nowrap\" style=\"width:200px; font-size:16px; white-space:pre;\">This very long preformatted line must stay unwrapped\nSecond pre line</div>\
                <div id=\"pl-box\" style=\"width:180px; font-size:16px; white-space:pre-line;\">  Alpha    beta   gamma   delta  \n   Epsilon    zeta   </div>\
                <div id=\"fx-pw-row\" style=\"display:flex; width:220px; font-size:16px;\">\
                    <div id=\"fx-pw-fixed\" style=\"width:40px; height:20px; flex-shrink:0;\"></div>\
                    <div id=\"fx-pw-text\" style=\"white-space:pre-wrap;\">Wrapping text inside constrained flex item</div>\
                </div>\
                <div id=\"pct-parent\" style=\"width:1000px;\">\
                    <div id=\"pct-block\" style=\"padding:0 6%;\"><div id=\"pct-inner\" style=\"height:20px;\">Hi</div></div>\
                    <div id=\"pct-ar\" style=\"padding-bottom:50%; height:0;\"></div>\
                </div>\
                <div id=\"pct-flex\" style=\"display:flex; flex-direction:column; width:1000px;\">\
                    <div id=\"pct-flex-item\" style=\"padding:0 6%;\"><div id=\"pct-flex-child\" style=\"height:20px;\">F</div></div>\
                </div>\
            </body>",
        );
        let styles = css::compute_styles(&doc, &[], false, 1280.0, 800.0, None, None);
        let (root, _) = build_layout(&doc, &styles, 1280.0, 800.0, 1.0, None, &FixedMetrics, &HashMap::new());

        let pw_wrap = find_box(&root, doc.get_element_by_id("pw-wrap").unwrap()).unwrap();
        assert!(
            pw_wrap.children.len() >= 2,
            "white-space:pre-wrap must wrap long line within 565px, got {} runs",
            pw_wrap.children.len()
        );
        for run in &pw_wrap.children {
            assert!(
                run.rect.w <= 565.5,
                "pre-wrap run must fit within 565px, got {}",
                run.rect.w
            );
            assert!(
                run.rect.x >= pw_wrap.rect.x - 0.5 && run.rect.x + run.rect.w <= pw_wrap.rect.x + 565.5,
                "centered pre-wrap run must remain inside container bounds"
            );
            if let BoxKind::TextRun { text, .. } = &run.kind {
                assert!(!text.ends_with(' '), "soft-wrapped pre-wrap line should trim hanging space: {:?}", text);
            }
        }

        let pw_pres = find_box(&root, doc.get_element_by_id("pw-pres").unwrap()).unwrap();
        assert_eq!(pw_pres.children.len(), 2, "pre-wrap must preserve explicit newline");
        match (&pw_pres.children[0].kind, &pw_pres.children[1].kind) {
            (BoxKind::TextRun { text: t0, .. }, BoxKind::TextRun { text: t1, .. }) => {
                assert_eq!(t0, "  Indented   words");
                assert_eq!(t1, "  Second line");
            }
            other => panic!("expected 2 TextRuns, got {other:?}"),
        }

        let pre_nowrap = find_box(&root, doc.get_element_by_id("pre-nowrap").unwrap()).unwrap();
        assert_eq!(pre_nowrap.children.len(), 2, "white-space:pre must split only on newline");
        assert!(
            pre_nowrap.children[0].rect.w > 200.0,
            "white-space:pre must not soft-wrap at 200px, got {}",
            pre_nowrap.children[0].rect.w
        );

        let pl_box = find_box(&root, doc.get_element_by_id("pl-box").unwrap()).unwrap();
        assert!(pl_box.children.len() >= 3, "white-space:pre-line must preserve newline and wrap at 180px, got {}", pl_box.children.len());
        let pl_texts: Vec<&str> = pl_box
            .children
            .iter()
            .filter_map(|b| match &b.kind {
                BoxKind::TextRun { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        for &t in &pl_texts {
            assert!(!t.contains("  "), "pre-line must collapse consecutive spaces: {t:?}");
            assert!(!t.starts_with(' ') && !t.ends_with(' '), "pre-line must trim spaces around breaks: {t:?}");
        }
        for run in &pl_box.children {
            assert!(run.rect.w <= 180.5, "pre-line run must fit within 180px, got {}", run.rect.w);
        }
        assert_eq!(pl_texts.last().copied(), Some("Epsilon zeta"));

        let fx_pw_text = find_box(&root, doc.get_element_by_id("fx-pw-text").unwrap()).unwrap();
        assert!(
            fx_pw_text.rect.w <= 180.5,
            "pre-wrap flex item must shrink using word min-content width, got {}",
            fx_pw_text.rect.w
        );
        assert!(
            fx_pw_text.children.len() >= 2,
            "pre-wrap flex item must wrap inside 180px, got {} runs",
            fx_pw_text.children.len()
        );

        let pct_block = find_box(&root, doc.get_element_by_id("pct-block").unwrap()).unwrap();
        let pct_inner = find_box(&root, doc.get_element_by_id("pct-inner").unwrap()).unwrap();
        assert!((pct_block.style.padding.left - 60.0).abs() < 0.5, "6% of 1000px must resolve to 60px, got {}", pct_block.style.padding.left);
        assert!((pct_block.style.padding.right - 60.0).abs() < 0.5, "6% of 1000px must resolve to 60px, got {}", pct_block.style.padding.right);
        assert!((pct_inner.rect.x - (pct_block.rect.x + 60.0)).abs() < 0.5, "child x must be inset by 60px");
        assert!((pct_inner.rect.w - 880.0).abs() < 0.5, "child width must be 1000 - 120 = 880px, got {}", pct_inner.rect.w);

        let pct_ar = find_box(&root, doc.get_element_by_id("pct-ar").unwrap()).unwrap();
        assert!((pct_ar.rect.h - 500.0).abs() < 0.5, "padding-bottom:50% of 1000px width must be 500px, got {}", pct_ar.rect.h);

        let pct_flex_item = find_box(&root, doc.get_element_by_id("pct-flex-item").unwrap()).unwrap();
        let pct_flex_child = find_box(&root, doc.get_element_by_id("pct-flex-child").unwrap()).unwrap();
        assert!((pct_flex_item.style.padding.left - 60.0).abs() < 0.5, "flex item padding:0 6% must resolve against flex iw=1000");
        assert!((pct_flex_child.rect.x - (pct_flex_item.rect.x + 60.0)).abs() < 0.5);
        assert!((pct_flex_child.rect.w - 880.0).abs() < 0.5);
    }

    #[test]
    fn phase10_layout_box_size_and_video_metadata_sizing() {
        fn find_node<'a>(b: &'a LayoutBox, target: NodeId) -> Option<&'a LayoutBox> {
            if b.node == target {
                return Some(b);
            }
            for ch in &b.children {
                if let Some(found) = find_node(ch, target) {
                    return Some(found);
                }
            }
            None
        }

        let box_sz = std::mem::size_of::<LayoutBox>();
        assert!(
            box_sz <= 256,
            "LayoutBox size must be <= 256 bytes, got {box_sz} bytes (BoxKind={} bytes)",
            std::mem::size_of::<BoxKind>()
        );

        let html = r#"<!doctype html><html><body style="margin:0"><video id="v" controls></video></body></html>"#;
        let doc = crate::web::html::parse_html(html);
        let vid = doc.get_element_by_id("v").expect("video node");
        let styles = css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let imgs = HashMap::new();
        let scrolls = HashMap::new();

        let (root_pre, _) = build_layout_ng_with_videos(
            &doc, &styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &imgs, &scrolls, None, None, None, None,
        );
        let v_pre = find_node(&root_pre, vid).expect("video box pre-metadata");
        assert!((v_pre.rect.w - 300.0).abs() < 0.5 && (v_pre.rect.h - 150.0).abs() < 0.5);

        let mut video_sizes = HashMap::new();
        video_sizes.insert(vid, (640, 360));
        let (root_meta, _) = build_layout_ng_with_videos(
            &doc, &styles, 800.0, 600.0, 1.0, None, &FixedMetrics, &imgs, &scrolls, None, None, None, Some(&video_sizes),
        );
        let v_meta = find_node(&root_meta, vid).expect("video box with metadata");
        assert!((v_meta.rect.w - 640.0).abs() < 0.5 && (v_meta.rect.h - 360.0).abs() < 0.5);
    }
}
