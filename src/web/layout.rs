use crate::web::css::{
    AlignItems, Clear, ComputedStyle, CursorKind, Display, Edges, FlexDirection, Float,
    GridPlacement, GridTrack, JustifyContent, Position, SizeVal, TextAlign, TransformOp,
    WhiteSpace,
};
use crate::web::dom::{Document, NodeId, NodeKind};
use std::collections::HashMap;

pub trait TextMetrics {
    fn measure(
        &self,
        text: &str,
        font_px: f32,
        bold: bool,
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
        for op in &style.transform {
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

#[derive(Clone, Debug)]
pub enum BoxKind {
    Container,
    TextRun { text: String, link_href: Option<String>, link_node: Option<NodeId> },
    Image { src: String, alt: String, link_href: Option<String>, link_node: Option<NodeId> },
    Input { value: String, placeholder: String, password: bool, focused: bool, multiline: bool },
    Button { label: String },
    Checkbox { checked: bool },
    Select { selected_label: String },
    Hr,
}

#[derive(Clone, Debug)]
pub struct LayoutBox {
    pub node: NodeId,
    pub rect: RectF,
    pub style: ComputedStyle,
    pub kind: BoxKind,
    pub sticky_bounds: Option<RectF>,
    pub has_special_desc: bool,
    pub children: Vec<LayoutBox>,
}

#[derive(Clone, Debug)]
pub struct HitInfo {
    pub node: NodeId,
    pub link_href: Option<String>,
    pub link_node: Option<NodeId>,
    pub cursor: CursorKind,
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

pub fn sticky_delta(b: &LayoutBox, scroll_y: f32) -> f32 {
    if b.style.position != Position::Sticky {
        return 0.0;
    }
    let Some(bounds) = b.sticky_bounds else { return 0.0 };
    if let SizeVal::Px(top_off) = b.style.top {
        let want = scroll_y + top_off - b.rect.y;
        let max_d = (bounds.y + bounds.h - b.rect.h - b.rect.y).max(0.0);
        want.clamp(0.0, max_d)
    } else {
        0.0
    }
}

pub fn paint_child_order(children: &[LayoutBox]) -> Vec<usize> {
    let mut neg: Vec<(i32, usize)> = Vec::new();
    let mut flow: Vec<usize> = Vec::new();
    let mut zero: Vec<usize> = Vec::new();
    let mut pos: Vec<(i32, usize)> = Vec::new();

    for (i, c) in children.iter().enumerate() {
        let positioned = c.style.position != Position::Static;
        if let Some(z) = c.style.z_index.filter(|_| positioned || c.style.is_stacking_context()) {
            if z < 0 {
                neg.push((z, i));
            } else if z > 0 {
                pos.push((z, i));
            } else {
                zero.push(i);
            }
        } else if positioned || c.style.is_stacking_context() {
            zero.push(i);
        } else {
            flow.push(i);
        }
    }
    neg.sort_by_key(|&(z, i)| (z, i));
    pos.sort_by_key(|&(z, i)| (z, i));

    let mut out = Vec::with_capacity(children.len());
    out.extend(neg.into_iter().map(|(_, i)| i));
    out.extend(flow);
    out.extend(zero);
    out.extend(pos.into_iter().map(|(_, i)| i));
    out
}

pub fn build_layout(
    doc: &Document,
    styles: &[ComputedStyle],
    viewport_w: f32,
    viewport_h: f32,
    zoom: f32,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> (LayoutBox, f32) {
    let z = zoom.max(0.25);
    let eff_w = (viewport_w / z).max(120.0);
    let eff_h = (viewport_h / z).max(120.0);
    let root_node = doc.body().unwrap_or(doc.root);
    let root_style = styles.get(root_node.0).cloned().unwrap_or_default();
    let vp_rect = RectF { x: 0.0, y: 0.0, w: eff_w, h: eff_h };
    let mut root_box = layout_block(
        doc,
        styles,
        root_node,
        &root_style,
        0.0,
        0.0,
        eff_w,
        Some(eff_h),
        vp_rect,
        vp_rect,
        None,
        None,
        focused,
        metrics,
        img_sizes,
    );
    if root_box.rect.w < eff_w {
        root_box.rect.w = eff_w;
    }
    mark_special_desc(&mut root_box);
    if z != 1.0 {
        scale_box(&mut root_box, z);
    }
    let total_h = root_box.rect.y + root_box.rect.h;
    (root_box, total_h)
}

fn mark_special_desc(b: &mut LayoutBox) -> bool {
    let mut special = b.style.position != Position::Static || !b.style.transform.is_empty();
    for c in &mut b.children {
        if mark_special_desc(c) {
            special = true;
        }
    }
    b.has_special_desc = b.children.iter().any(|c| {
        c.has_special_desc || c.style.position != Position::Static || !c.style.transform.is_empty()
    });
    special
}

fn scale_size(s: SizeVal, z: f32) -> SizeVal {
    match s {
        SizeVal::Px(p) => SizeVal::Px(p * z),
        other => other,
    }
}

fn scale_box(b: &mut LayoutBox, z: f32) {
    b.rect.x *= z;
    b.rect.y *= z;
    b.rect.w *= z;
    b.rect.h *= z;
    if let Some(sb) = &mut b.sticky_bounds {
        sb.x *= z;
        sb.y *= z;
        sb.w *= z;
        sb.h *= z;
    }
    b.style.font_size *= z;
    b.style.border_radius *= z;
    b.style.row_gap *= z;
    b.style.col_gap *= z;
    b.style.padding = scale_edges(b.style.padding, z);
    b.style.border_width = scale_edges(b.style.border_width, z);
    b.style.top = scale_size(b.style.top, z);
    b.style.right = scale_size(b.style.right, z);
    b.style.bottom = scale_size(b.style.bottom, z);
    b.style.left = scale_size(b.style.left, z);
    b.style.transform_origin = (scale_size(b.style.transform_origin.0, z), scale_size(b.style.transform_origin.1, z));
    for op in &mut b.style.transform {
        if let TransformOp::Translate(tx, ty) = op {
            *tx = scale_size(*tx, z);
            *ty = scale_size(*ty, z);
        }
    }
    for c in &mut b.children {
        scale_box(c, z);
    }
}

fn scale_edges(e: Edges, z: f32) -> Edges {
    Edges { top: e.top * z, right: e.right * z, bottom: e.bottom * z, left: e.left * z }
}

fn resolve_width(avail: f32, st: &ComputedStyle) -> f32 {
    let pad_b = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let margin_x = if st.margin_auto_left { 0.0 } else { st.margin.left }
        + if st.margin_auto_right { 0.0 } else { st.margin.right };
    let mut w = match st.width {
        SizeVal::Px(px) => {
            if st.box_sizing_border {
                px.max(pad_b)
            } else {
                px + pad_b
            }
        }
        SizeVal::Pct(pct) => avail * pct / 100.0,
        SizeVal::Auto => (avail - margin_x).max(0.0),
    };
    match st.max_width {
        SizeVal::Px(px) => w = w.min(if st.box_sizing_border { px } else { px + pad_b }),
        SizeVal::Pct(pct) => w = w.min(avail * pct / 100.0),
        SizeVal::Auto => {}
    }
    match st.min_width {
        SizeVal::Px(px) => w = w.max(if st.box_sizing_border { px } else { px + pad_b }),
        SizeVal::Pct(pct) => w = w.max(avail * pct / 100.0),
        SizeVal::Auto => {}
    }
    w.max(0.0)
}

fn resolve_opt_len(v: SizeVal, basis: Option<f32>) -> Option<f32> {
    match v {
        SizeVal::Px(px) => Some(px),
        SizeVal::Pct(p) => basis.map(|b| b * p / 100.0),
        SizeVal::Auto => None,
    }
}

fn float_span_at(floats: &[FloatRect], y: f32, min_x: f32, max_w: f32) -> (f32, f32) {
    let mut left = min_x;
    let mut right = min_x + max_w;
    for f in floats {
        if y >= f.y && y < f.y + f.h {
            if f.side == Float::Left {
                left = left.max(f.x + f.w);
            } else if f.side == Float::Right {
                right = right.min(f.x);
            }
        }
    }
    (left, (right - left).max(40.0))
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

fn compute_img_size(
    st: &ComputedStyle,
    src: &str,
    avail_w: f32,
    avail_h: Option<f32>,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> (f32, f32) {
    let nat = img_sizes
        .get(src)
        .copied()
        .filter(|&(iw, ih)| iw > 0 && ih > 0)
        .map(|(iw, ih)| (iw as f32, ih as f32));
    let w_opt = resolve_opt_len(st.width, Some(avail_w));
    let h_opt = resolve_opt_len(st.height, avail_h);
    let (mut w, mut h) = match (w_opt, h_opt) {
        (Some(ew), Some(eh)) => (ew, eh),
        (Some(ew), None) => match nat {
            Some((nw, nh)) => (ew, ew * nh / nw),
            None => (ew, 80.0),
        },
        (None, Some(eh)) => match nat {
            Some((nw, nh)) => (eh * nw / nh, eh),
            None => (120.0, eh),
        },
        (None, None) => nat.unwrap_or((120.0, 80.0)),
    };
    if let Some(mw) = resolve_opt_len(st.max_width, Some(avail_w)) {
        if w > mw && w > 0.0 {
            let ratio = mw / w;
            w = mw;
            if h_opt.is_none() {
                h *= ratio;
            }
        }
    }
    (w.max(0.0), h.max(0.0))
}

#[allow(clippy::too_many_arguments)]
fn layout_block(
    doc: &Document,
    styles: &[ComputedStyle],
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
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> LayoutBox {
    let box_w = resolve_width(avail_w, st);
    let bx = if st.margin_auto_left && st.margin_auto_right && box_w < avail_w {
        x + (avail_w - box_w) * 0.5
    } else if st.margin_auto_left && box_w < avail_w {
        x + (avail_w - box_w) - st.margin.right
    } else {
        x + st.margin.left
    };
    let by = y + st.margin.top;
    let inner_x = bx + st.border_width.left + st.padding.left;
    let inner_y = by + st.border_width.top + st.padding.top;
    let inner_w = (box_w - st.padding.left - st.padding.right - st.border_width.left - st.border_width.right).max(0.0);
    let my_avail_h = resolve_opt_len(st.height, avail_h).map(|h| {
        if st.box_sizing_border {
            (h - st.padding.top - st.padding.bottom - st.border_width.top - st.border_width.bottom).max(0.0)
        } else {
            h.max(0.0)
        }
    });

    let elem_tag = doc.elem(id).map(|e| e.tag.as_str()).unwrap_or("");
    let cur_href = doc
        .elem(id)
        .filter(|e| e.tag == "a")
        .and_then(|e| e.get_attr("href"))
        .or(link_href);
    let cur_link = if doc.elem(id).is_some_and(|e| e.tag == "a" && e.get_attr("href").is_some()) {
        Some(id)
    } else {
        link_node
    };

    if elem_tag == "hr" {
        return LayoutBox {
            node: id,
            rect: RectF { x: bx, y: by, w: box_w, h: 1.0_f32.max(st.border_width.top) },
            style: st.clone(),
            kind: BoxKind::Hr,
            sticky_bounds: None,
            has_special_desc: false,
            children: Vec::new(),
        };
    }

    if elem_tag == "img" {
        let e = doc.elem(id).unwrap();
        let src = e.get_attr("src").unwrap_or("").to_string();
        let alt = e.get_attr("alt").unwrap_or("").to_string();
        let (iw, ih) = compute_img_size(st, &src, avail_w, avail_h, img_sizes);
        let pad_x = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
        let pad_y = st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
        let full_w = iw + pad_x;
        let full_h = ih + pad_y;
        let ix = if st.margin_auto_left && st.margin_auto_right && full_w < avail_w {
            x + (avail_w - full_w) * 0.5
        } else if st.margin_auto_left && full_w < avail_w {
            x + (avail_w - full_w) - st.margin.right
        } else {
            x + st.margin.left
        };
        return LayoutBox {
            node: id,
            rect: RectF { x: ix, y: by, w: full_w, h: full_h },
            style: st.clone(),
            kind: BoxKind::Image {
                src,
                alt,
                link_href: cur_href.map(String::from),
                link_node: cur_link,
            },
            sticky_bounds: None,
            has_special_desc: false,
            children: Vec::new(),
        };
    }

    let establishes_cb = st.position != Position::Static || !st.transform.is_empty();
    let est_cb_rect = RectF { x: bx, y: by, w: box_w, h: my_avail_h.unwrap_or(0.0) };
    let child_cb = if establishes_cb { est_cb_rect } else { containing_cb };

    let mut children = Vec::new();
    let mut deferred_abs: Vec<NodeId> = Vec::new();
    let mut floats: Vec<FloatRect> = Vec::new();
    let mut cur_y = inner_y;

    if st.display == Display::Flex {
        let h = layout_flex(
            doc, styles, id, st, inner_x, inner_y, inner_w, my_avail_h, child_cb, vp,
            cur_href, cur_link, focused, metrics, img_sizes, &mut children, &mut deferred_abs,
        );
        cur_y += h;
    } else if st.display == Display::Grid {
        let h = layout_grid(
            doc, styles, id, st, inner_x, inner_y, inner_w, my_avail_h, child_cb, vp,
            cur_href, cur_link, focused, metrics, img_sizes, &mut children, &mut deferred_abs,
        );
        cur_y += h;
    } else if st.display == Display::Table {
        let h = layout_table(
            doc, styles, id, inner_x, inner_y, inner_w, child_cb, vp,
            cur_href, cur_link, focused, metrics, img_sizes, &mut children,
        );
        cur_y += h;
    } else {
        let child_ids = &doc.nodes[id.0].children;
        let mut inline_run: Vec<InlineItem> = Vec::new();
        let flush_inlines = |items: &mut Vec<InlineItem>, cy: &mut f32, fl: &[FloatRect], out: &mut Vec<LayoutBox>| {
            if items.is_empty() {
                return;
            }
            let (lx, lw) = float_span_at(fl, *cy, inner_x, inner_w);
            let h = wrap_inline_items(items, lx, *cy, lw, st.text_align, metrics, out);
            *cy += h;
            items.clear();
        };
        let mut prev_mb = 0.0f32;
        for &cid in child_ids {
            match &doc.nodes[cid.0].kind {
                NodeKind::Comment(_) | NodeKind::Fragment => continue,
                NodeKind::Text(txt) => {
                    let s = if st.white_space == WhiteSpace::Pre { txt.clone() } else { collapse_ws(txt) };
                    if !s.is_empty() && !(s == " " && inline_run.is_empty()) {
                        inline_run.push(InlineItem::Text {
                            node: cid,
                            text: s,
                            style: st.clone(),
                            link_href: cur_href.map(String::from),
                            link_node: cur_link,
                        });
                    }
                }
                NodeKind::Element(e) => {
                    let cst = &styles[cid.0];
                    if cst.display == Display::None {
                        continue;
                    }
                    if matches!(cst.position, Position::Absolute | Position::Fixed) {
                        deferred_abs.push(cid);
                        continue;
                    }
                    if cst.float != Float::None {
                        flush_inlines(&mut inline_run, &mut cur_y, &floats, &mut children);
                        let est_w = match cst.width {
                            SizeVal::Auto => (inner_w * 0.5).max(80.0),
                            _ => resolve_width(inner_w, cst),
                        };
                        let mut fy = cur_y;
                        let mut fx = inner_x;
                        for _ in 0..8 {
                            let (lx, lw) = float_span_at(&floats, fy, inner_x, inner_w);
                            if est_w <= lw + 0.5 || floats.is_empty() {
                                fx = if cst.float == Float::Left { lx } else { lx + lw - est_w };
                                break;
                            }
                            let next_y = floats
                                .iter()
                                .filter(|f| f.y + f.h > fy)
                                .map(|f| f.y + f.h)
                                .fold(f32::INFINITY, f32::min);
                            if next_y.is_finite() {
                                fy = next_y;
                            } else {
                                break;
                            }
                        }
                        let fbox = layout_block(
                            doc, styles, cid, cst, fx, fy, est_w, my_avail_h, child_cb, vp,
                            cur_href, cur_link, focused, metrics, img_sizes,
                        );
                        floats.push(FloatRect {
                            x: fbox.rect.x,
                            y: fbox.rect.y,
                            w: fbox.rect.w,
                            h: fbox.rect.h + cst.margin.bottom,
                            side: cst.float,
                        });
                        children.push(fbox);
                        continue;
                    }
                    if cst.clear != Clear::None {
                        flush_inlines(&mut inline_run, &mut cur_y, &floats, &mut children);
                        cur_y = clear_y(&floats, cur_y, cst.clear);
                        prev_mb = 0.0;
                    }
                    if e.tag == "br" {
                        inline_run.push(InlineItem::Break { line_h: st.font_size * st.line_height });
                        continue;
                    }
                    if is_control_or_inline(e.tag.as_str(), cst.display) {
                        collect_inline_elem(
                            doc, styles, cid, cst, child_cb, vp, cur_href, cur_link, focused, metrics, img_sizes, &mut inline_run,
                        );
                    } else {
                        flush_inlines(&mut inline_run, &mut cur_y, &floats, &mut children);
                        let combined = if prev_mb >= 0.0 && cst.margin.top >= 0.0 {
                            prev_mb.max(cst.margin.top)
                        } else if prev_mb <= 0.0 && cst.margin.top <= 0.0 {
                            prev_mb.min(cst.margin.top)
                        } else {
                            prev_mb + cst.margin.top
                        };
                        cur_y += combined - prev_mb - cst.margin.top;
                        let mut cbox = layout_block(
                            doc, styles, cid, cst, inner_x, cur_y, inner_w, my_avail_h, child_cb, vp,
                            cur_href, cur_link, focused, metrics, img_sizes,
                        );
                        if cst.display == Display::ListItem {
                            let bullet_y = cbox.rect.y + cst.padding.top;
                            cbox.children.insert(
                                0,
                                LayoutBox {
                                    node: cid,
                                    rect: RectF { x: cbox.rect.x - 16.0, y: bullet_y, w: 12.0, h: cst.font_size * cst.line_height },
                                    style: cst.clone(),
                                    kind: BoxKind::TextRun { text: "•".into(), link_href: None, link_node: None },
                                    sticky_bounds: None,
                                    has_special_desc: false,
                                    children: Vec::new(),
                                },
                            );
                        }
                        prev_mb = cst.margin.bottom;
                        cur_y = cbox.rect.y + cbox.rect.h + cst.margin.bottom;
                        children.push(cbox);
                    }
                }
                NodeKind::Document => {}
            }
        }
        flush_inlines(&mut inline_run, &mut cur_y, &floats, &mut children);
    }

    if !floats.is_empty() && (st.clips_overflow() || doc.body() == Some(id)) {
        for f in &floats {
            cur_y = cur_y.max(f.y + f.h);
        }
    }

    let mut content_h = (cur_y - inner_y).max(0.0);
    if let Some(eh) = my_avail_h {
        content_h = eh;
    }
    if let Some(min_h) = resolve_opt_len(st.min_height, avail_h) {
        let mh = if st.box_sizing_border {
            (min_h - st.padding.top - st.padding.bottom - st.border_width.top - st.border_width.bottom).max(0.0)
        } else {
            min_h
        };
        content_h = content_h.max(mh);
    }
    if let Some(max_h) = resolve_opt_len(st.max_height, avail_h) {
        let mh = if st.box_sizing_border {
            (max_h - st.padding.top - st.padding.bottom - st.border_width.top - st.border_width.bottom).max(0.0)
        } else {
            max_h
        };
        content_h = content_h.min(mh);
    }

    let total_h = content_h + st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;
    let final_rect = RectF { x: bx, y: by, w: box_w, h: total_h };
    let resolved_cb = if establishes_cb { final_rect } else { containing_cb };

    for ch in &mut children {
        if ch.style.position == Position::Sticky {
            ch.sticky_bounds = Some(final_rect);
        }
    }

    for cid in deferred_abs {
        let cst = &styles[cid.0];
        let oop = layout_out_of_flow(doc, styles, cid, cst, resolved_cb, vp, cur_href, cur_link, focused, metrics, img_sizes);
        children.push(oop);
    }

    let mut result = LayoutBox {
        node: id,
        rect: final_rect,
        style: st.clone(),
        kind: BoxKind::Container,
        sticky_bounds: (st.position == Position::Sticky).then_some(containing_cb),
        has_special_desc: false,
        children,
    };

    if st.position == Position::Relative {
        let dx = resolve_opt_len(st.left, Some(avail_w))
            .or_else(|| resolve_opt_len(st.right, Some(avail_w)).map(|r| -r))
            .unwrap_or(0.0);
        let dy = resolve_opt_len(st.top, avail_h)
            .or_else(|| resolve_opt_len(st.bottom, avail_h).map(|b| -b))
            .unwrap_or(0.0);
        if dx != 0.0 || dy != 0.0 {
            shift_box(&mut result, dx, dy);
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn layout_out_of_flow(
    doc: &Document,
    styles: &[ComputedStyle],
    id: NodeId,
    st: &ComputedStyle,
    parent_cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> LayoutBox {
    let cb = if st.position == Position::Fixed { vp } else { parent_cb };
    let left_o = resolve_opt_len(st.left, Some(cb.w));
    let right_o = resolve_opt_len(st.right, Some(cb.w));
    let top_o = resolve_opt_len(st.top, Some(cb.h));
    let bottom_o = resolve_opt_len(st.bottom, Some(cb.h));

    let avail_w = match (st.width, left_o, right_o) {
        (SizeVal::Auto, Some(l), Some(r)) => (cb.w - l - r).max(0.0),
        _ => cb.w,
    };
    let mut tmp_style = st.clone();
    if matches!(st.height, SizeVal::Auto) {
        if let (Some(t), Some(b)) = (top_o, bottom_o) {
            tmp_style.height = SizeVal::Px((cb.h - t - b).max(0.0));
        }
    }

    let mut b = layout_block(
        doc, styles, id, &tmp_style, 0.0, 0.0, avail_w, Some(cb.h), cb, vp, link_href, link_node, focused, metrics, img_sizes,
    );
    b.style = st.clone();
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

enum FlexItem {
    Elem(NodeId),
    Text(NodeId, String),
}

fn intrinsic_width(
    doc: &Document,
    styles: &[ComputedStyle],
    id: NodeId,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    avail_w: f32,
) -> f32 {
    let st = &styles[id.0];
    let pad_b = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    if let Some(e) = doc.elem(id) {
        match e.tag.as_str() {
            "img" => {
                let src = e.get_attr("src").unwrap_or("");
                return (compute_img_size(st, src, avail_w, None, img_sizes).0 + pad_b).min(avail_w.max(0.0));
            }
            "input" => {
                let kind = e.get_attr("type").unwrap_or("text").to_ascii_lowercase();
                if kind == "checkbox" || kind == "radio" {
                    return 18.0;
                }
                if matches!(kind.as_str(), "submit" | "button" | "reset") {
                    let label = if e.value.is_empty() { "Submit" } else { e.value.as_str() };
                    let (tw, _) = metrics.measure(label, st.font_size, false, false, false, &st.font_family);
                    return (tw + 24.0).max(56.0);
                }
                return 210.0;
            }
            "button" => {
                let label = doc.text_content(id);
                let (tw, _) = metrics.measure(label.trim(), st.font_size, st.font_bold, false, false, &st.font_family);
                return (tw + 24.0).max(52.0);
            }
            _ => {}
        }
    }
    let has_block_child = doc.nodes[id.0].children.iter().any(|&c| {
        matches!(doc.nodes[c.0].kind, NodeKind::Element(_))
            && styles[c.0].display != Display::None
            && !matches!(styles[c.0].display, Display::Inline | Display::InlineBlock)
    });
    let content_w = if has_block_child {
        if st.display == Display::Flex && st.flex_dir == FlexDirection::Row {
            let mut sum = 0.0f32;
            let mut cnt = 0usize;
            for &c in &doc.nodes[id.0].children {
                if styles[c.0].display == Display::None
                    || matches!(styles[c.0].position, Position::Absolute | Position::Fixed)
                {
                    continue;
                }
                match &doc.nodes[c.0].kind {
                    NodeKind::Element(_) => {
                        let cw = match styles[c.0].width {
                            SizeVal::Px(px) => {
                                let cpb = styles[c.0].padding.left
                                    + styles[c.0].padding.right
                                    + styles[c.0].border_width.left
                                    + styles[c.0].border_width.right;
                                if styles[c.0].box_sizing_border { px.max(cpb) } else { px + cpb }
                            }
                            _ => intrinsic_width(doc, styles, c, metrics, img_sizes, avail_w),
                        };
                        sum += cw;
                        cnt += 1;
                    }
                    NodeKind::Text(t) => {
                        let s = collapse_ws(t);
                        if !s.trim().is_empty() {
                            let (tw, _) = metrics.measure(s.trim(), st.font_size, st.font_bold, st.font_italic, st.font_mono, &st.font_family);
                            sum += tw;
                            cnt += 1;
                        }
                    }
                    _ => {}
                }
            }
            sum + st.col_gap * cnt.saturating_sub(1) as f32
        } else {
            doc.nodes[id.0]
                .children
                .iter()
                .filter_map(|&c| {
                    if !matches!(doc.nodes[c.0].kind, NodeKind::Element(_)) || styles[c.0].display == Display::None {
                        return None;
                    }
                    Some(intrinsic_width(doc, styles, c, metrics, img_sizes, avail_w))
                })
                .fold(0.0f32, f32::max)
        }
    } else {
        let txt = doc.text_content(id);
        let collapsed = if st.white_space == WhiteSpace::Pre { txt } else { collapse_ws(&txt) };
        let (tw, _) = metrics.measure(collapsed.trim(), st.font_size, st.font_bold, st.font_italic, st.font_mono, &st.font_family);
        tw
    };
    (content_w + pad_b).min(avail_w.max(pad_b))
}

#[allow(clippy::too_many_arguments)]
fn layout_flex_item(
    doc: &Document,
    styles: &[ComputedStyle],
    parent_st: &ComputedStyle,
    item: &FlexItem,
    item_w: f32,
    avail_h: Option<f32>,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> LayoutBox {
    match item {
        FlexItem::Text(tid, text) => {
            let (tw, _) = metrics.measure(text, parent_st.font_size, parent_st.font_bold, parent_st.font_italic, parent_st.font_mono, &parent_st.font_family);
            let lh = parent_st.font_size * parent_st.line_height;
            LayoutBox {
                node: *tid,
                rect: RectF { x: 0.0, y: 0.0, w: tw.min(item_w.max(tw)), h: lh },
                style: parent_st.clone(),
                kind: BoxKind::TextRun {
                    text: text.clone(),
                    link_href: link_href.map(String::from),
                    link_node,
                },
                sticky_bounds: None,
                has_special_desc: false,
                children: Vec::new(),
            }
        }
        FlexItem::Elem(cid) => {
            let cst = &styles[cid.0];
            let mut tmp = cst.clone();
            tmp.width = SizeVal::Px(item_w.max(0.0));
            tmp.box_sizing_border = true;
            let mut b = layout_block(doc, styles, *cid, &tmp, 0.0, 0.0, item_w.max(0.0), avail_h, cb, vp, link_href, link_node, focused, metrics, img_sizes);
            b.style = cst.clone();
            b
        }
    }
}

fn flex_base_width(
    doc: &Document,
    styles: &[ComputedStyle],
    parent_st: &ComputedStyle,
    item: &FlexItem,
    iw: f32,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
) -> f32 {
    match item {
        FlexItem::Text(_, s) => {
            let (tw, _) = metrics.measure(s, parent_st.font_size, parent_st.font_bold, parent_st.font_italic, parent_st.font_mono, &parent_st.font_family);
            tw.min(iw)
        }
        FlexItem::Elem(cid) => {
            let cst = &styles[cid.0];
            let pad_b = cst.padding.left + cst.padding.right + cst.border_width.left + cst.border_width.right;
            let mut w = match cst.width {
                SizeVal::Px(px) => {
                    if cst.box_sizing_border {
                        px.max(pad_b)
                    } else {
                        px + pad_b
                    }
                }
                SizeVal::Pct(p) => (iw * p / 100.0).max(pad_b),
                SizeVal::Auto => intrinsic_width(doc, styles, *cid, metrics, img_sizes, iw),
            };
            if let Some(mw) = resolve_opt_len(cst.max_width, Some(iw)) {
                w = w.min(if cst.box_sizing_border { mw } else { mw + pad_b });
            }
            if let Some(mn) = resolve_opt_len(cst.min_width, Some(iw)) {
                w = w.max(if cst.box_sizing_border { mn } else { mn + pad_b });
            }
            w.max(0.0)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_flex(
    doc: &Document,
    styles: &[ComputedStyle],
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
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    out: &mut Vec<LayoutBox>,
    deferred_abs: &mut Vec<NodeId>,
) -> f32 {
    let mut items = Vec::new();
    for &c in &doc.nodes[id.0].children {
        match &doc.nodes[c.0].kind {
            NodeKind::Text(t) => {
                let s = if st.white_space == WhiteSpace::Pre { t.clone() } else { collapse_ws(t) };
                if !s.trim().is_empty() {
                    items.push(FlexItem::Text(c, s.trim().to_string()));
                }
            }
            NodeKind::Element(_) => {
                if styles[c.0].display == Display::None {
                    continue;
                }
                if matches!(styles[c.0].position, Position::Absolute | Position::Fixed) {
                    deferred_abs.push(c);
                    continue;
                }
                items.push(FlexItem::Elem(c));
            }
            _ => {}
        }
    }
    if items.is_empty() {
        return 0.0;
    }

    if st.flex_dir == FlexDirection::Column {
        let mut boxes = Vec::with_capacity(items.len());
        let mut grows = Vec::with_capacity(items.len());
        for item in &items {
            let (grow, item_w) = match item {
                FlexItem::Text(_, _) => (
                    0.0,
                    flex_base_width(doc, styles, st, item, iw, metrics, img_sizes),
                ),
                FlexItem::Elem(cid) => {
                    let cst = &styles[cid.0];
                    let al = cst.align_self.unwrap_or(st.align);
                    let w = if matches!(cst.width, SizeVal::Auto) && al == AlignItems::Stretch {
                        iw
                    } else {
                        flex_base_width(doc, styles, st, item, iw, metrics, img_sizes)
                    };
                    (cst.flex_grow.max(0.0), w)
                }
            };
            let b = layout_flex_item(doc, styles, st, item, item_w, avail_h, cb, vp, link_href, link_node, focused, metrics, img_sizes);
            grows.push(grow);
            boxes.push(b);
        }
        let gap_total = st.row_gap * boxes.len().saturating_sub(1) as f32;
        let used_h: f32 = boxes.iter().map(|b| b.rect.h).sum();
        let grow_sum: f32 = grows.iter().sum();
        let mut free_h = avail_h.map_or(0.0, |h| (h - used_h - gap_total).max(0.0));
        if grow_sum > 0.0 && free_h > 0.0 {
            for (b, &g) in boxes.iter_mut().zip(grows.iter()) {
                if g > 0.0 {
                    b.rect.h += free_h * g / grow_sum;
                }
            }
            free_h = 0.0;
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
        for mut b in boxes {
            let align = b.style.align_self.unwrap_or(st.align);
            let dx = match align {
                AlignItems::Center => (iw - b.rect.w) * 0.5,
                AlignItems::End => iw - b.rect.w,
                _ => 0.0,
            };
            if align == AlignItems::Stretch && matches!(b.style.width, SizeVal::Auto) {
                b.rect.w = iw;
            }
            let (ox, oy) = (b.rect.x, b.rect.y);
            shift_box(&mut b, ix + dx - ox, cy - oy);
            cy += b.rect.h + extra_gap;
            out.push(b);
        }
        return (cy - iy - extra_gap).max(0.0);
    }

    let col_gap = st.col_gap;
    let base_widths: Vec<f32> = items
        .iter()
        .map(|it| flex_base_width(doc, styles, st, it, iw, metrics, img_sizes))
        .collect();

    let mut lines: Vec<Vec<(usize, f32)>> = Vec::new();
    if st.flex_wrap {
        let mut cur_line = Vec::new();
        let mut cur_w = 0.0f32;
        for (i, &bw) in base_widths.iter().enumerate() {
            let add_w = if cur_line.is_empty() { bw } else { col_gap + bw };
            if !cur_line.is_empty() && cur_w + add_w > iw {
                lines.push(std::mem::take(&mut cur_line));
                cur_w = bw;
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

    let mut cy = iy;
    for (li, line_spec) in lines.into_iter().enumerate() {
        if li > 0 {
            cy += st.row_gap;
        }
        let line_gap_total = col_gap * line_spec.len().saturating_sub(1) as f32;
        let base_sum: f32 = line_spec.iter().map(|&(_, bw)| bw).sum();
        let grow_sum: f32 = line_spec
            .iter()
            .map(|&(i, _)| match &items[i] {
                FlexItem::Elem(cid) => styles[cid.0].flex_grow.max(0.0),
                FlexItem::Text(_, _) => 0.0,
            })
            .sum();
        let grow_free = (iw - base_sum - line_gap_total).max(0.0);

        let mut boxes = Vec::with_capacity(line_spec.len());
        for (i, bw) in line_spec {
            let g = match &items[i] {
                FlexItem::Elem(cid) => styles[cid.0].flex_grow.max(0.0),
                FlexItem::Text(_, _) => 0.0,
            };
            let target_w = if grow_sum > 0.0 && g > 0.0 {
                bw + grow_free * g / grow_sum
            } else {
                bw
            };
            boxes.push(layout_flex_item(doc, styles, st, &items[i], target_w, avail_h, cb, vp, link_href, link_node, focused, metrics, img_sizes));
        }

        let used: f32 = boxes.iter().map(|b| b.rect.w).sum();
        let free = (iw - used - line_gap_total).max(0.0);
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
        let row_h = boxes.iter().map(|b| b.rect.h).fold(0.0f32, f32::max);
        for mut b in boxes {
            let align = b.style.align_self.unwrap_or(st.align);
            let dy = match align {
                AlignItems::Center => (row_h - b.rect.h) * 0.5,
                AlignItems::End => row_h - b.rect.h,
                _ => 0.0,
            };
            if align == AlignItems::Stretch {
                b.rect.h = row_h;
            }
            let dx = cx - b.rect.x;
            let dy_total = cy + dy - b.rect.y;
            shift_box(&mut b, dx, dy_total);
            cx += b.rect.w + extra_gap;
            out.push(b);
        }
        cy += row_h;
    }
    (cy - iy).max(0.0)
}

#[allow(clippy::too_many_arguments)]
fn layout_grid(
    doc: &Document,
    styles: &[ComputedStyle],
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
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    out: &mut Vec<LayoutBox>,
    deferred_abs: &mut Vec<NodeId>,
) -> f32 {
    let mut kids = Vec::new();
    for &c in &doc.nodes[id.0].children {
        if !matches!(doc.nodes[c.0].kind, NodeKind::Element(_)) || styles[c.0].display == Display::None {
            continue;
        }
        if matches!(styles[c.0].position, Position::Absolute | Position::Fixed) {
            deferred_abs.push(c);
            continue;
        }
        kids.push(c);
    }
    if kids.is_empty() {
        return 0.0;
    }

    let expanded = expand_grid_tracks(&st.grid_template_cols, iw, st.col_gap);
    let col_tracks: Vec<GridTrack> = expanded.iter().map(|(t, _)| t.clone()).collect();
    let auto_fit_flags: Vec<bool> = expanded.iter().map(|(_, af)| *af).collect();
    let num_cols = col_tracks.len().max(1);

    let mut placed: Vec<(NodeId, usize, usize, usize, usize)> = Vec::with_capacity(kids.len());
    let mut occ: Vec<Vec<bool>> = Vec::new();
    let ensure_rows = |occ: &mut Vec<Vec<bool>>, rows: usize| {
        while occ.len() < rows {
            occ.push(vec![false; num_cols]);
        }
    };
    let resolve_span = |p: GridPlacement, limit: usize| -> (Option<usize>, usize) {
        let s = p.start.map(|n| if n < 0 { (limit as i32 + 1 + n).max(1) as usize - 1 } else { (n - 1).max(0) as usize });
        let span = if let Some(sp) = p.span {
            sp.max(1) as usize
        } else if let (Some(st_i), Some(end_n)) = (s, p.end) {
            let e = if end_n < 0 { (limit as i32 + 1 + end_n).max(0) as usize } else { (end_n - 1).max(0) as usize };
            e.saturating_sub(st_i).max(1)
        } else {
            1
        };
        (s, span.min(limit.max(1)))
    };

    for &cid in &kids {
        let cst = &styles[cid.0];
        let (cs, cspan) = resolve_span(cst.grid_col, num_cols);
        let (rs, rspan) = resolve_span(cst.grid_row, 64);
        if let (Some(c0), Some(r0)) = (cs, rs) {
            let col0 = c0.min(num_cols - 1);
            let cw_span = cspan.min(num_cols - col0);
            ensure_rows(&mut occ, r0 + rspan);
            for row in occ.iter_mut().skip(r0).take(rspan) {
                for cell in row.iter_mut().skip(col0).take(cw_span) {
                    *cell = true;
                }
            }
            placed.push((cid, r0, col0, rspan, cw_span));
        }
    }

    let mut cur_r = 0usize;
    let mut cur_c = 0usize;
    for &cid in &kids {
        if placed.iter().any(|p| p.0 == cid) {
            continue;
        }
        let cst = &styles[cid.0];
        let (cs, cspan) = resolve_span(cst.grid_col, num_cols);
        let (rs, rspan) = resolve_span(cst.grid_row, 64);
        let cw_span = cspan.min(num_cols);
        let (placed_r, placed_c) = if let Some(c0) = cs {
            let col0 = c0.min(num_cols - 1);
            let cws = cw_span.min(num_cols - col0);
            let mut r = rs.unwrap_or(0);
            loop {
                ensure_rows(&mut occ, r + rspan);
                let free = (r..r + rspan).all(|rr| (col0..col0 + cws).all(|cc| !occ[rr][cc]));
                if free {
                    break (r, col0);
                }
                r += 1;
            }
        } else {
            let mut r = rs.unwrap_or(cur_r);
            let mut c = if rs.is_some() { 0 } else { cur_c };
            loop {
                if c + cw_span > num_cols {
                    r += 1;
                    c = 0;
                    continue;
                }
                ensure_rows(&mut occ, r + rspan);
                let free = (r..r + rspan).all(|rr| (c..c + cw_span).all(|cc| !occ[rr][cc]));
                if free {
                    cur_r = r;
                    cur_c = c + cw_span;
                    break (r, c);
                }
                c += 1;
            }
        };
        let cws = cw_span.min(num_cols - placed_c);
        ensure_rows(&mut occ, placed_r + rspan);
        for row in occ.iter_mut().skip(placed_r).take(rspan) {
            for cell in row.iter_mut().skip(placed_c).take(cws) {
                *cell = true;
            }
        }
        placed.push((cid, placed_r, placed_c, rspan, cws));
    }

    let mut collapsed = vec![false; num_cols];
    for (c, flag) in collapsed.iter_mut().enumerate() {
        let is_af = auto_fit_flags.get(c).copied().unwrap_or(false);
        if is_af && !occ.iter().any(|row| row.get(c).copied().unwrap_or(false)) {
            *flag = true;
        }
    }
    let col_widths = resolve_track_sizes(&col_tracks, num_cols, iw, st.col_gap, &collapsed);

    let num_rows = occ.len().max(st.grid_template_rows.len()).max(1);
    let mut row_heights = vec![0.0f32; num_rows];
    for (r, rh) in row_heights.iter_mut().enumerate() {
        let tr = st.grid_template_rows.get(r).or(st.grid_auto_rows.as_ref());
        if let Some(t) = tr {
            *rh = match t {
                GridTrack::Px(px) => *px,
                GridTrack::Pct(p) => avail_h.map_or(0.0, |h| h * p / 100.0),
                GridTrack::MinMax(lo, _) => track_min_px(lo, avail_h.unwrap_or(0.0)),
                _ => 0.0,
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
    for (cid, r0, c0, rspan, cspan) in &placed {
        let cst = &styles[cid.0];
        let active_span = (*c0..*c0 + *cspan).filter(|&c| !collapsed[c]).count();
        let cell_w: f32 = col_widths[*c0..*c0 + *cspan].iter().sum::<f32>()
            + st.col_gap * active_span.saturating_sub(1) as f32;
        let b = layout_block(doc, styles, *cid, cst, 0.0, 0.0, cell_w, avail_h, cb, vp, link_href, link_node, focused, metrics, img_sizes);
        if *rspan == 1 {
            row_heights[*r0] = row_heights[*r0].max(b.rect.h + cst.margin.top + cst.margin.bottom);
        }
        item_boxes.push((b, *r0, *c0, *rspan, *cspan, cell_w));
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
        let dx = match j_align {
            AlignItems::Center => (cell_w - b.rect.w) * 0.5,
            AlignItems::End => cell_w - b.rect.w,
            _ => 0.0,
        };
        let dy = match a_align {
            AlignItems::Center => (cell_h - b.rect.h) * 0.5,
            AlignItems::End => cell_h - b.rect.h,
            _ => 0.0,
        };
        if j_align == AlignItems::Stretch && matches!(b.style.width, SizeVal::Auto) {
            b.rect.w = cell_w;
        }
        if a_align == AlignItems::Stretch && matches!(b.style.height, SizeVal::Auto) {
            b.rect.h = cell_h;
        }
        let (bx, by) = (b.rect.x, b.rect.y);
        shift_box(&mut b, col_x[c0] + dx - bx, row_y[r0] + dy - by);
        out.push(b);
    }
    total_h
}

fn expand_grid_tracks(tracks: &[GridTrack], avail: f32, gap: f32) -> Vec<(GridTrack, bool)> {
    if tracks.is_empty() {
        return vec![(GridTrack::Fr(1.0), false)];
    }
    let mut out = Vec::new();
    for t in tracks {
        match t {
            GridTrack::AutoFill(inner) => {
                let min_w = track_min_px(inner, avail).max(40.0);
                let count = ((avail + gap) / (min_w + gap)).floor().max(1.0) as usize;
                for _ in 0..count.min(64) {
                    out.push(((**inner).clone(), false));
                }
            }
            GridTrack::AutoFit(inner) => {
                let min_w = track_min_px(inner, avail).max(40.0);
                let count = ((avail + gap) / (min_w + gap)).floor().max(1.0) as usize;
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
        _ => 0.0,
    }
}

fn resolve_track_sizes(
    tracks: &[GridTrack],
    count: usize,
    avail: f32,
    gap: f32,
    collapsed: &[bool],
) -> Vec<f32> {
    let active_count = (0..count).filter(|&i| !collapsed.get(i).copied().unwrap_or(false)).count();
    let gaps = gap * active_count.saturating_sub(1) as f32;
    let usable = (avail - gaps).max(0.0);

    let mut sizes = vec![0.0f32; count];
    let mut min_sz = vec![0.0f32; count];
    let mut max_px: Vec<Option<f32>> = vec![None; count];
    let mut fr_w = vec![0.0f32; count];
    let mut frozen = vec![false; count];

    for i in 0..count {
        if collapsed.get(i).copied().unwrap_or(false) {
            frozen[i] = true;
            continue;
        }
        let t = tracks.get(i).unwrap_or(&GridTrack::Fr(1.0));
        match t {
            GridTrack::Px(px) => {
                sizes[i] = *px;
                frozen[i] = true;
            }
            GridTrack::Pct(p) => {
                sizes[i] = usable * p / 100.0;
                frozen[i] = true;
            }
            GridTrack::Fr(f) => fr_w[i] = (*f).max(0.0),
            GridTrack::Auto => fr_w[i] = 1.0,
            GridTrack::MinMax(lo, hi) => {
                let lo_px = track_min_px(lo, usable);
                min_sz[i] = lo_px;
                sizes[i] = lo_px;
                match hi.as_ref() {
                    GridTrack::Fr(f) => fr_w[i] = (*f).max(0.0),
                    GridTrack::Px(px) => {
                        fr_w[i] = 1.0;
                        max_px[i] = Some((*px).max(lo_px));
                    }
                    GridTrack::Pct(p) => {
                        fr_w[i] = 1.0;
                        max_px[i] = Some((usable * p / 100.0).max(lo_px));
                    }
                    _ => fr_w[i] = 1.0,
                }
            }
            _ => fr_w[i] = 1.0,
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
            } else if let Some(mx) = max_px[i] {
                if share > mx {
                    sizes[i] = mx;
                    frozen[i] = true;
                    clamped_any = true;
                }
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
    styles: &[ComputedStyle],
    table: NodeId,
    ix: f32,
    iy: f32,
    iw: f32,
    cb: RectF,
    vp: RectF,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    out: &mut Vec<LayoutBox>,
) -> f32 {
    let mut tr_ids = Vec::new();
    for &child in &doc.nodes[table.0].children {
        let Some(e) = doc.elem(child) else { continue };
        match e.tag.as_str() {
            "tr" => tr_ids.push(child),
            "thead" | "tbody" | "tfoot" => {
                for &sub in &doc.nodes[child.0].children {
                    if doc.elem(sub).is_some_and(|se| se.tag == "tr") {
                        tr_ids.push(sub);
                    }
                }
            }
            _ => {}
        }
    }
    let mut rows = Vec::new();
    for id in tr_ids {
        let cells: Vec<NodeId> = doc.nodes[id.0]
            .children
            .iter()
            .copied()
            .filter(|&c| doc.elem(c).is_some_and(|e| matches!(e.tag.as_str(), "td" | "th")))
            .collect();
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return 0.0;
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let col_w = (iw / cols as f32).max(24.0);
    let mut cy = iy;
    for cells in rows {
        let mut row_boxes = Vec::new();
        let mut row_h = 0.0f32;
        for (ci, cid) in cells.iter().enumerate() {
            let cst = &styles[cid.0];
            let b = layout_block(
                doc, styles, *cid, cst, ix + ci as f32 * col_w, cy, col_w, None, cb, vp,
                link_href, link_node, focused, metrics, img_sizes,
            );
            row_h = row_h.max(b.rect.h);
            row_boxes.push(b);
        }
        for mut b in row_boxes {
            b.rect.h = row_h;
            out.push(b);
        }
        cy += row_h;
    }
    (cy - iy).max(0.0)
}

fn shift_box(b: &mut LayoutBox, dx: f32, dy: f32) {
    b.rect.x += dx;
    b.rect.y += dy;
    if let Some(sb) = &mut b.sticky_bounds {
        sb.x += dx;
        sb.y += dy;
    }
    for c in &mut b.children {
        shift_box(c, dx, dy);
    }
}

fn is_control_or_inline(tag: &str, d: Display) -> bool {
    if tag == "img" && d == Display::Block {
        return false;
    }
    matches!(tag, "img" | "input" | "button" | "textarea" | "select")
        || matches!(d, Display::Inline | Display::InlineBlock)
}

enum InlineItem {
    Text { node: NodeId, text: String, style: ComputedStyle, link_href: Option<String>, link_node: Option<NodeId> },
    Leaf(LayoutBox),
    Break { line_h: f32 },
}

#[allow(clippy::too_many_arguments)]
fn collect_inline_elem(
    doc: &Document,
    styles: &[ComputedStyle],
    id: NodeId,
    st: &ComputedStyle,
    cb: RectF,
    vp: RectF,
    parent_href: Option<&str>,
    parent_link: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    img_sizes: &HashMap<String, (u32, u32)>,
    out: &mut Vec<InlineItem>,
) {
    let Some(e) = doc.elem(id) else { return };
    let href = if e.tag == "a" { e.get_attr("href").or(parent_href) } else { parent_href };
    let lnode = if e.tag == "a" && e.get_attr("href").is_some() { Some(id) } else { parent_link };

    if st.display == Display::InlineBlock && !matches!(e.tag.as_str(), "img" | "input" | "button" | "textarea" | "select") {
        let est_w = match st.width {
            SizeVal::Px(v) => v + st.padding.left + st.padding.right + st.border_width.left + st.border_width.right,
            SizeVal::Pct(p) => (cb.w * p / 100.0).max(20.0),
            SizeVal::Auto => {
                let txt = doc.text_content(id);
                let (tw, _) = metrics.measure(&txt, st.font_size, st.font_bold, st.font_italic, st.font_mono, &st.font_family);
                (tw + st.padding.left + st.padding.right + st.border_width.left + st.border_width.right + 4.0).min(cb.w.max(60.0))
            }
        };
        let b = layout_block(doc, styles, id, st, 0.0, 0.0, est_w, None, cb, vp, href, lnode, focused, metrics, img_sizes);
        out.push(InlineItem::Leaf(b));
        return;
    }

    match e.tag.as_str() {
        "img" => {
            let src = e.get_attr("src").unwrap_or("").to_string();
            let alt = e.get_attr("alt").unwrap_or("").to_string();
            let (w, h) = compute_img_size(st, &src, cb.w, None, img_sizes);
            out.push(InlineItem::Leaf(LayoutBox {
                node: id,
                rect: RectF { x: 0.0, y: 0.0, w, h },
                style: st.clone(),
                kind: BoxKind::Image { src, alt, link_href: href.map(String::from), link_node: lnode },
                sticky_bounds: None,
                has_special_desc: false,
                children: Vec::new(),
            }));
            return;
        }
        "input" => {
            let kind = e.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            if kind == "hidden" {
                return;
            }
            if kind == "checkbox" || kind == "radio" {
                out.push(InlineItem::Leaf(LayoutBox {
                    node: id,
                    rect: RectF { x: 0.0, y: 0.0, w: 18.0, h: 18.0 },
                    style: st.clone(),
                    kind: BoxKind::Checkbox { checked: e.checked },
                    sticky_bounds: None,
                    has_special_desc: false,
                    children: Vec::new(),
                }));
                return;
            }
            if kind == "submit" || kind == "button" || kind == "reset" {
                let label = if e.value.is_empty() { "Submit".to_string() } else { e.value.clone() };
                let (tw, th) = metrics.measure(&label, st.font_size, false, false, false, &st.font_family);
                out.push(InlineItem::Leaf(LayoutBox {
                    node: id,
                    rect: RectF { x: 0.0, y: 0.0, w: (tw + 24.0).max(56.0), h: th + 12.0 },
                    style: st.clone(),
                    kind: BoxKind::Button { label },
                    sticky_bounds: None,
                    has_special_desc: false,
                    children: Vec::new(),
                }));
                return;
            }
            let w = match st.width { SizeVal::Px(v) => v, _ => 210.0 };
            out.push(InlineItem::Leaf(LayoutBox {
                node: id,
                rect: RectF { x: 0.0, y: 0.0, w, h: st.font_size * 1.4 + 10.0 },
                style: st.clone(),
                kind: BoxKind::Input {
                    value: e.value.clone(),
                    placeholder: e.get_attr("placeholder").unwrap_or("").to_string(),
                    password: kind == "password",
                    focused: focused == Some(id),
                    multiline: false,
                },
                sticky_bounds: None,
                has_special_desc: false,
                children: Vec::new(),
            }));
            return;
        }
        "textarea" => {
            let w = match st.width { SizeVal::Px(v) => v, _ => 280.0 };
            let h = match st.height { SizeVal::Px(v) => v, _ => 76.0 };
            out.push(InlineItem::Leaf(LayoutBox {
                node: id,
                rect: RectF { x: 0.0, y: 0.0, w, h },
                style: st.clone(),
                kind: BoxKind::Input {
                    value: e.value.clone(),
                    placeholder: e.get_attr("placeholder").unwrap_or("").to_string(),
                    password: false,
                    focused: focused == Some(id),
                    multiline: true,
                },
                sticky_bounds: None,
                has_special_desc: false,
                children: Vec::new(),
            }));
            return;
        }
        "select" => {
            let mut options = Vec::new();
            collect_select_options(doc, id, &mut options);
            let selected_label = if !e.value.is_empty() {
                options
                    .iter()
                    .find(|(val, text, _)| val.as_deref() == Some(e.value.as_str()) || text == &e.value)
                    .map(|(_, text, _)| text.clone())
            } else {
                None
            }
            .or_else(|| options.iter().find(|(_, _, sel)| *sel).map(|(_, text, _)| text.clone()))
            .or_else(|| options.first().map(|(_, text, _)| text.clone()))
            .unwrap_or_default();
            let w = match st.width {
                SizeVal::Px(v) => v,
                _ => {
                    let max_w = options
                        .iter()
                        .map(|(_, text, _)| {
                            metrics
                                .measure(text, st.font_size, false, false, false, &st.font_family)
                                .0
                        })
                        .fold(0.0_f32, f32::max);
                    (max_w + 36.0).clamp(90.0, 280.0)
                }
            };
            let h = match st.height {
                SizeVal::Px(v) => v,
                _ => st.font_size * 1.4 + 10.0,
            };
            out.push(InlineItem::Leaf(LayoutBox {
                node: id,
                rect: RectF { x: 0.0, y: 0.0, w, h },
                style: st.clone(),
                kind: BoxKind::Select { selected_label },
                sticky_bounds: None,
                has_special_desc: false,
                children: Vec::new(),
            }));
            return;
        }
        "button" => {
            let label = doc.text_content(id).trim().to_string();
            let (tw, th) = metrics.measure(&label, st.font_size, st.font_bold, false, false, &st.font_family);
            out.push(InlineItem::Leaf(LayoutBox {
                node: id,
                rect: RectF { x: 0.0, y: 0.0, w: (tw + 24.0).max(52.0), h: th + 12.0 },
                style: st.clone(),
                kind: BoxKind::Button { label },
                sticky_bounds: None,
                has_special_desc: false,
                children: Vec::new(),
            }));
            return;
        }
        _ => {}
    }

    for &cid in &doc.nodes[id.0].children {
        match &doc.nodes[cid.0].kind {
            NodeKind::Text(t) => {
                let s = if st.white_space == WhiteSpace::Pre { t.clone() } else { collapse_ws(t) };
                if !s.is_empty() {
                    out.push(InlineItem::Text {
                        node: cid,
                        text: s,
                        style: st.clone(),
                        link_href: href.map(String::from),
                        link_node: lnode,
                    });
                }
            }
            NodeKind::Element(ce) => {
                let cst = &styles[cid.0];
                if cst.display == Display::None {
                    continue;
                }
                if ce.tag == "br" {
                    out.push(InlineItem::Break { line_h: st.font_size * st.line_height });
                } else {
                    collect_inline_elem(doc, styles, cid, cst, cb, vp, href, lnode, focused, metrics, img_sizes, out);
                }
            }
            _ => {}
        }
    }
}

fn wrap_inline_items(
    items: &[InlineItem],
    start_x: f32,
    start_y: f32,
    max_w: f32,
    align: TextAlign,
    metrics: &dyn TextMetrics,
    out: &mut Vec<LayoutBox>,
) -> f32 {
    let mut lines: Vec<(Vec<LayoutBox>, f32, f32)> = Vec::new();
    let mut cur_line: Vec<LayoutBox> = Vec::new();
    let mut cur_w = 0.0f32;
    let mut cur_h = 0.0f32;
    let avail = max_w.max(60.0);

    let commit_line = |lines: &mut Vec<(Vec<LayoutBox>, f32, f32)>,
                       line: &mut Vec<LayoutBox>,
                       w: &mut f32,
                       h: &mut f32,
                       fallback_h: f32| {
        let lh = if *h > 0.0 { *h } else { fallback_h };
        lines.push((std::mem::take(line), *w, lh));
        *w = 0.0;
        *h = 0.0;
    };

    for item in items {
        match item {
            InlineItem::Break { line_h } => {
                commit_line(&mut lines, &mut cur_line, &mut cur_w, &mut cur_h, *line_h);
            }
            InlineItem::Leaf(b) => {
                if !cur_line.is_empty() && cur_w + b.rect.w > avail {
                    commit_line(&mut lines, &mut cur_line, &mut cur_w, &mut cur_h, 20.0);
                }
                let mut lb = b.clone();
                let dx = cur_w - lb.rect.x;
                let dy = -lb.rect.y;
                shift_box(&mut lb, dx, dy);
                cur_w += lb.rect.w + 4.0;
                cur_h = cur_h.max(lb.rect.h + 2.0);
                cur_line.push(lb);
            }
            InlineItem::Text { node, text, style, link_href, link_node } => {
                let lh = style.font_size * style.line_height;
                if style.white_space == WhiteSpace::Pre {
                    for (li, seg) in text.split('\n').enumerate() {
                        if li > 0 {
                            commit_line(&mut lines, &mut cur_line, &mut cur_w, &mut cur_h, lh);
                        }
                        if !seg.is_empty() {
                            let (tw, _) = metrics.measure(seg, style.font_size, style.font_bold, style.font_italic, style.font_mono, &style.font_family);
                            cur_line.push(LayoutBox {
                                node: *node,
                                rect: RectF { x: cur_w, y: 0.0, w: tw, h: lh },
                                style: style.clone(),
                                kind: BoxKind::TextRun { text: seg.to_string(), link_href: link_href.clone(), link_node: *link_node },
                                sticky_bounds: None,
                                has_special_desc: false,
                                children: Vec::new(),
                            });
                            cur_w += tw;
                            cur_h = cur_h.max(lh);
                        }
                    }
                    continue;
                }

                if style.white_space == WhiteSpace::NoWrap {
                    if !text.is_empty() && !(cur_line.is_empty() && text == " ") {
                        let (tw, _) = metrics.measure(text, style.font_size, style.font_bold, style.font_italic, style.font_mono, &style.font_family);
                        cur_line.push(LayoutBox {
                            node: *node,
                            rect: RectF { x: cur_w, y: 0.0, w: tw, h: lh },
                            style: style.clone(),
                            kind: BoxKind::TextRun { text: text.clone(), link_href: link_href.clone(), link_node: *link_node },
                            sticky_bounds: None,
                            has_special_desc: false,
                            children: Vec::new(),
                        });
                        cur_w += tw;
                        cur_h = cur_h.max(lh);
                    }
                    continue;
                }

                for token in split_words(text) {
                    let (tw, _) = metrics.measure(token, style.font_size, style.font_bold, style.font_italic, style.font_mono, &style.font_family);
                    if !cur_line.is_empty() && token != " " && cur_w + tw > avail {
                        commit_line(&mut lines, &mut cur_line, &mut cur_w, &mut cur_h, lh);
                    }
                    if cur_line.is_empty() && token == " " {
                        continue;
                    }
                    cur_line.push(LayoutBox {
                        node: *node,
                        rect: RectF { x: cur_w, y: 0.0, w: tw, h: lh },
                        style: style.clone(),
                        kind: BoxKind::TextRun { text: token.to_string(), link_href: link_href.clone(), link_node: *link_node },
                        sticky_bounds: None,
                        has_special_desc: false,
                        children: Vec::new(),
                    });
                    cur_w += tw;
                    cur_h = cur_h.max(lh);
                }
            }
        }
    }
    if !cur_line.is_empty() {
        commit_line(&mut lines, &mut cur_line, &mut cur_w, &mut cur_h, 20.0);
    }

    let mut cy = start_y;
    for (line, lw, lh) in lines {
        let dx = match align {
            TextAlign::Center => ((avail - lw) * 0.5).max(0.0),
            TextAlign::Right => (avail - lw).max(0.0),
            TextAlign::Left => 0.0,
        };
        for mut b in line {
            let bh = b.rect.h;
            shift_box(&mut b, start_x + dx, cy + (lh - bh) * 0.5);
            out.push(b);
        }
        cy += lh;
    }
    (cy - start_y).max(0.0)
}

fn split_words(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b' ' {
            out.push(&s[i..i + 1]);
            i += 1;
        } else {
            let start = i;
            while i < b.len() && b[i] != b' ' {
                i += 1;
            }
            out.push(&s[start..i]);
        }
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

fn collect_select_options(doc: &Document, id: NodeId, out: &mut Vec<(Option<String>, String, bool)>) {
    for &cid in &doc.nodes[id.0].children {
        if let Some(ce) = doc.elem(cid) {
            if ce.tag == "option" {
                let val = ce.get_attr("value").map(String::from);
                let text = doc.text_content(cid).trim().to_string();
                let selected = ce.get_attr("selected").is_some();
                out.push((val, text, selected));
            } else {
                collect_select_options(doc, cid, out);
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

pub fn hit_test(root: &LayoutBox, vx: f32, vy: f32, scroll_x: f32, scroll_y: f32, vh: f32) -> Option<HitInfo> {
    hit_test_inner(root, vx, vy, scroll_x, scroll_y, false, 0.0, vh)
}

#[allow(clippy::too_many_arguments)]
fn hit_test_inner(
    root: &LayoutBox,
    vx: f32,
    vy: f32,
    scroll_x: f32,
    scroll_y: f32,
    in_fixed: bool,
    sticky_off: f32,
    vh: f32,
) -> Option<HitInfo> {
    let now_fixed = in_fixed || root.style.position == Position::Fixed;
    let eff_scroll_x = if now_fixed { 0.0 } else { scroll_x };
    let eff_scroll_y = if now_fixed { 0.0 } else { scroll_y };
    let next_sticky = sticky_off + sticky_delta(root, eff_scroll_y);
    let screen_rect = RectF {
        x: root.rect.x - eff_scroll_x,
        y: root.rect.y - eff_scroll_y + next_sticky,
        w: root.rect.w,
        h: root.rect.h,
    };

    let (lx, ly) = if !root.style.transform.is_empty() {
        let inv = Mat2D::for_box(screen_rect, &root.style).invert()?;
        inv.apply(vx, vy)
    } else {
        (vx, vy)
    };

    if root.style.clips_overflow() && !screen_rect.contains(lx, ly) {
        return None;
    }

    let order = paint_child_order(&root.children);
    for idx in order.into_iter().rev() {
        if let Some(h) = hit_test_inner(&root.children[idx], lx, ly, scroll_x, scroll_y, now_fixed, next_sticky, vh) {
            return Some(h);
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
            cursor: if link_href.is_some() { CursorKind::Pointer } else { CursorKind::Text },
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Image { link_href, link_node, .. } => Some(HitInfo {
            node: root.node,
            link_href: link_href.clone(),
            link_node: *link_node,
            cursor: if link_href.is_some() { CursorKind::Pointer } else { CursorKind::Default },
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Input { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: CursorKind::Text,
            is_input: true,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Button { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: CursorKind::Pointer,
            is_input: false,
            is_button: true,
            is_checkbox: false,
            is_select: false,
        }),
        BoxKind::Checkbox { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: CursorKind::Pointer,
            is_input: false,
            is_button: false,
            is_checkbox: true,
            is_select: false,
        }),
        BoxKind::Select { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: CursorKind::Pointer,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: true,
        }),
        _ => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: root.style.cursor,
            is_input: false,
            is_button: false,
            is_checkbox: false,
            is_select: false,
        }),
    }
}

pub fn extract_selected_text(root: &LayoutBox, y1: f32, y2: f32) -> String {
    let (lo, hi) = (y1.min(y2), y1.max(y2));
    let mut parts = Vec::new();
    collect_selected(root, lo, hi, &mut parts);
    parts.join("")
}

fn collect_selected(b: &LayoutBox, lo: f32, hi: f32, out: &mut Vec<String>) {
    if let BoxKind::TextRun { text, .. } = &b.kind {
        let mid = b.rect.y + b.rect.h * 0.5;
        if mid >= lo && mid <= hi {
            out.push(text.clone());
        }
    }
    for c in &b.children {
        collect_selected(c, lo, hi, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::{css, html};

    struct FixedMetrics;
    impl TextMetrics for FixedMetrics {
        fn measure(&self, text: &str, font_px: f32, _b: bool, _i: bool, _m: bool, _f: &[String]) -> (f32, f32) {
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
}
