use crate::web::css::{
    AlignItems, ComputedStyle, CursorKind, Display, Edges, FlexDirection, JustifyContent,
    SizeVal, TextAlign, WhiteSpace,
};
use crate::web::dom::{Document, NodeId, NodeKind};

pub trait TextMetrics {
    fn measure(&self, text: &str, font_px: f32, bold: bool, italic: bool, mono: bool) -> (f32, f32);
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

#[derive(Clone, Debug)]
pub enum BoxKind {
    Container,
    TextRun { text: String, link_href: Option<String>, link_node: Option<NodeId> },
    Image { src: String, alt: String, link_href: Option<String>, link_node: Option<NodeId> },
    Input { value: String, placeholder: String, password: bool, focused: bool },
    Button { label: String },
    Checkbox { checked: bool },
    Hr,
}

#[derive(Clone, Debug)]
pub struct LayoutBox {
    pub node: NodeId,
    pub rect: RectF,
    pub style: ComputedStyle,
    pub kind: BoxKind,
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
}

pub fn build_layout(
    doc: &Document,
    styles: &[ComputedStyle],
    viewport_w: f32,
    zoom: f32,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
) -> (LayoutBox, f32) {
    let eff_w = (viewport_w / zoom.max(0.25)).max(120.0);
    let root_node = doc.body().unwrap_or(doc.root);
    let root_style = styles.get(root_node.0).cloned().unwrap_or_default();
    let mut root_box = layout_block(
        doc,
        styles,
        root_node,
        &root_style,
        0.0,
        0.0,
        eff_w,
        None,
        None,
        focused,
        metrics,
    );
    if root_box.rect.w < eff_w {
        root_box.rect.w = eff_w;
    }
    if zoom != 1.0 {
        scale_box(&mut root_box, zoom);
    }
    let total_h = root_box.rect.y + root_box.rect.h;
    (root_box, total_h)
}

fn scale_box(b: &mut LayoutBox, z: f32) {
    b.rect.x *= z;
    b.rect.y *= z;
    b.rect.w *= z;
    b.rect.h *= z;
    b.style.font_size *= z;
    b.style.border_radius *= z;
    b.style.padding = scale_edges(b.style.padding, z);
    b.style.border_width = scale_edges(b.style.border_width, z);
    for c in &mut b.children {
        scale_box(c, z);
    }
}

fn scale_edges(e: Edges, z: f32) -> Edges {
    Edges { top: e.top * z, right: e.right * z, bottom: e.bottom * z, left: e.left * z }
}

fn resolve_width(avail: f32, st: &ComputedStyle) -> f32 {
    let pad_b = st.padding.left + st.padding.right + st.border_width.left + st.border_width.right;
    let margin_x = if st.margin_auto_x { 0.0 } else { st.margin.left + st.margin.right };
    let mut w = match st.width {
        SizeVal::Px(px) => px + pad_b,
        SizeVal::Pct(pct) => avail * pct / 100.0,
        SizeVal::Auto => (avail - margin_x).max(0.0),
    };
    match st.max_width {
        SizeVal::Px(px) => w = w.min(px + pad_b),
        SizeVal::Pct(pct) => w = w.min(avail * pct / 100.0),
        SizeVal::Auto => {}
    }
    match st.min_width {
        SizeVal::Px(px) => w = w.max(px + pad_b),
        SizeVal::Pct(pct) => w = w.max(avail * pct / 100.0),
        SizeVal::Auto => {}
    }
    w.max(0.0)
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
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
) -> LayoutBox {
    let box_w = resolve_width(avail_w, st);
    let bx = if st.margin_auto_x && box_w < avail_w {
        x + (avail_w - box_w) * 0.5
    } else {
        x + st.margin.left
    };
    let by = y + st.margin.top;
    let inner_x = bx + st.border_width.left + st.padding.left;
    let inner_y = by + st.border_width.top + st.padding.top;
    let inner_w = (box_w - st.padding.left - st.padding.right - st.border_width.left - st.border_width.right).max(0.0);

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
            children: Vec::new(),
        };
    }

    let mut children = Vec::new();
    let mut cur_y = inner_y;

    if st.display == Display::Flex {
        let h = layout_flex(doc, styles, id, st, inner_x, inner_y, inner_w, cur_href, cur_link, focused, metrics, &mut children);
        cur_y += h;
    } else if st.display == Display::Table {
        let h = layout_table(doc, styles, id, inner_x, inner_y, inner_w, cur_href, cur_link, focused, metrics, &mut children);
        cur_y += h;
    } else {
        let child_ids = &doc.nodes[id.0].children;
        let mut inline_run: Vec<InlineItem> = Vec::new();
        let flush_inlines = |items: &mut Vec<InlineItem>, cy: &mut f32, out: &mut Vec<LayoutBox>| {
            if items.is_empty() {
                return;
            }
            let h = wrap_inline_items(items, inner_x, *cy, inner_w, st.text_align, metrics, out);
            *cy += h;
            items.clear();
        };
        let mut prev_mb = 0.0f32;
        for &cid in child_ids {
            match &doc.nodes[cid.0].kind {
                NodeKind::Comment(_) => continue,
                NodeKind::Text(txt) => {
                    let s = if st.white_space == WhiteSpace::Pre {
                        txt.clone()
                    } else {
                        collapse_ws(txt)
                    };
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
                    if e.tag == "br" {
                        inline_run.push(InlineItem::Break { line_h: st.font_size * st.line_height });
                        continue;
                    }
                    if is_control_or_inline(e.tag.as_str(), cst.display) {
                        collect_inline_elem(doc, styles, cid, cst, cur_href, cur_link, focused, metrics, &mut inline_run);
                    } else {
                        flush_inlines(&mut inline_run, &mut cur_y, &mut children);
                        let collapse = prev_mb.min(cst.margin.top);
                        cur_y -= collapse;
                        let mut cbox = layout_block(doc, styles, cid, cst, inner_x, cur_y, inner_w, cur_href, cur_link, focused, metrics);
                        if cst.display == Display::ListItem {
                            let bullet_y = cbox.rect.y + cst.padding.top;
                            cbox.children.insert(
                                0,
                                LayoutBox {
                                    node: cid,
                                    rect: RectF { x: cbox.rect.x - 16.0, y: bullet_y, w: 12.0, h: cst.font_size * cst.line_height },
                                    style: cst.clone(),
                                    kind: BoxKind::TextRun { text: "•".into(), link_href: None, link_node: None },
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
        flush_inlines(&mut inline_run, &mut cur_y, &mut children);
    }

    let content_h = (cur_y - inner_y).max(0.0);
    let min_h = match st.height {
        SizeVal::Px(px) => px,
        _ => 0.0,
    };
    let total_h = content_h.max(min_h) + st.padding.top + st.padding.bottom + st.border_width.top + st.border_width.bottom;

    LayoutBox {
        node: id,
        rect: RectF { x: bx, y: by, w: box_w, h: total_h },
        style: st.clone(),
        kind: BoxKind::Container,
        children,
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
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    out: &mut Vec<LayoutBox>,
) -> f32 {
    let kids: Vec<NodeId> = doc.nodes[id.0]
        .children
        .iter()
        .copied()
        .filter(|&c| {
            matches!(doc.nodes[c.0].kind, NodeKind::Element(_))
                && styles[c.0].display != Display::None
        })
        .collect();
    if kids.is_empty() {
        return 0.0;
    }
    if st.flex_dir == FlexDirection::Column {
        let mut cy = iy;
        for (idx, cid) in kids.iter().enumerate() {
            if idx > 0 {
                cy += st.gap;
            }
            let cst = &styles[cid.0];
            let b = layout_block(doc, styles, *cid, cst, ix, cy, iw, link_href, link_node, focused, metrics);
            cy = b.rect.y + b.rect.h + cst.margin.bottom;
            out.push(b);
        }
        return (cy - iy).max(0.0);
    }

    let gap_total = st.gap * kids.len().saturating_sub(1) as f32;
    let grow_sum: f32 = kids.iter().map(|c| styles[c.0].flex_grow).sum();
    let base_w = ((iw - gap_total) / kids.len() as f32).max(40.0);
    let mut boxes = Vec::with_capacity(kids.len());
    let mut used = 0.0f32;
    for cid in &kids {
        let cst = &styles[cid.0];
        let target_w = if grow_sum > 0.0 && cst.flex_grow > 0.0 {
            ((iw - gap_total) * cst.flex_grow / grow_sum).max(40.0)
        } else {
            match cst.width {
                SizeVal::Px(px) => px + cst.padding.left + cst.padding.right,
                SizeVal::Pct(p) => (iw * p / 100.0).max(20.0),
                SizeVal::Auto => base_w,
            }
        };
        let b = layout_block(doc, styles, *cid, cst, 0.0, 0.0, target_w, link_href, link_node, focused, metrics);
        used += b.rect.w;
        boxes.push(b);
    }
    let free = (iw - used - gap_total).max(0.0);
    let (mut cx, extra_gap) = match st.justify {
        JustifyContent::Start => (ix, st.gap),
        JustifyContent::Center => (ix + free * 0.5, st.gap),
        JustifyContent::End => (ix + free, st.gap),
        JustifyContent::SpaceBetween if boxes.len() > 1 => (ix, st.gap + free / (boxes.len() - 1) as f32),
        JustifyContent::SpaceAround => {
            let eg = free / boxes.len() as f32;
            (ix + eg * 0.5, st.gap + eg)
        }
        _ => (ix, st.gap),
    };
    let row_h = boxes.iter().map(|b| b.rect.h).fold(0.0f32, f32::max);
    for mut b in boxes {
        let dy = match st.align {
            AlignItems::Center => (row_h - b.rect.h) * 0.5,
            AlignItems::End => row_h - b.rect.h,
            _ => 0.0,
        };
        if st.align == AlignItems::Stretch {
            b.rect.h = row_h;
        }
        let dx = cx - b.rect.x;
        let dy_total = iy + dy - b.rect.y;
        shift_box(&mut b, dx, dy_total);
        cx += b.rect.w + extra_gap;
        out.push(b);
    }
    row_h
}

#[allow(clippy::too_many_arguments)]
fn layout_table(
    doc: &Document,
    styles: &[ComputedStyle],
    table: NodeId,
    ix: f32,
    iy: f32,
    iw: f32,
    link_href: Option<&str>,
    link_node: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    out: &mut Vec<LayoutBox>,
) -> f32 {
    let mut rows = Vec::new();
    for id in doc.iter_elements(table) {
        if id != table && doc.elem(id).is_some_and(|e| e.tag == "tr") {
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
                doc,
                styles,
                *cid,
                cst,
                ix + ci as f32 * col_w,
                cy,
                col_w,
                link_href,
                link_node,
                focused,
                metrics,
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
    for c in &mut b.children {
        shift_box(c, dx, dy);
    }
}

fn is_control_or_inline(tag: &str, d: Display) -> bool {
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
    parent_href: Option<&str>,
    parent_link: Option<NodeId>,
    focused: Option<NodeId>,
    metrics: &dyn TextMetrics,
    out: &mut Vec<InlineItem>,
) {
    let Some(e) = doc.elem(id) else { return };
    let href = if e.tag == "a" { e.get_attr("href").or(parent_href) } else { parent_href };
    let lnode = if e.tag == "a" && e.get_attr("href").is_some() { Some(id) } else { parent_link };

    match e.tag.as_str() {
        "img" => {
            let src = e.get_attr("src").unwrap_or("").to_string();
            let alt = e.get_attr("alt").unwrap_or("").to_string();
            let w = match st.width { SizeVal::Px(v) => v, _ => 120.0 };
            let h = match st.height { SizeVal::Px(v) => v, _ => 80.0 };
            out.push(InlineItem::Leaf(LayoutBox {
                node: id,
                rect: RectF { x: 0.0, y: 0.0, w, h },
                style: st.clone(),
                kind: BoxKind::Image { src, alt, link_href: href.map(String::from), link_node: lnode },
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
                    children: Vec::new(),
                }));
                return;
            }
            if kind == "submit" || kind == "button" || kind == "reset" {
                let label = if e.value.is_empty() { "Submit".to_string() } else { e.value.clone() };
                let (tw, th) = metrics.measure(&label, st.font_size, false, false, false);
                out.push(InlineItem::Leaf(LayoutBox {
                    node: id,
                    rect: RectF { x: 0.0, y: 0.0, w: (tw + 24.0).max(56.0), h: th + 12.0 },
                    style: st.clone(),
                    kind: BoxKind::Button { label },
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
                },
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
                },
                children: Vec::new(),
            }));
            return;
        }
        "button" => {
            let label = doc.text_content(id).trim().to_string();
            let (tw, th) = metrics.measure(&label, st.font_size, st.font_bold, false, false);
            out.push(InlineItem::Leaf(LayoutBox {
                node: id,
                rect: RectF { x: 0.0, y: 0.0, w: (tw + 24.0).max(52.0), h: th + 12.0 },
                style: st.clone(),
                kind: BoxKind::Button { label },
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
                    collect_inline_elem(doc, styles, cid, cst, href, lnode, focused, metrics, out);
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
                lb.rect.x = cur_w;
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
                            let (tw, _) = metrics.measure(seg, style.font_size, style.font_bold, style.font_italic, style.font_mono);
                            cur_line.push(LayoutBox {
                                node: *node,
                                rect: RectF { x: cur_w, y: 0.0, w: tw, h: lh },
                                style: style.clone(),
                                kind: BoxKind::TextRun { text: seg.to_string(), link_href: link_href.clone(), link_node: *link_node },
                                children: Vec::new(),
                            });
                            cur_w += tw;
                            cur_h = cur_h.max(lh);
                        }
                    }
                    continue;
                }

                for token in split_words(text) {
                    let (tw, _) = metrics.measure(token, style.font_size, style.font_bold, style.font_italic, style.font_mono);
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
    for (mut line, lw, lh) in lines {
        let dx = match align {
            TextAlign::Center => ((avail - lw) * 0.5).max(0.0),
            TextAlign::Right => (avail - lw).max(0.0),
            TextAlign::Left => 0.0,
        };
        for b in &mut line {
            b.rect.x += start_x + dx;
            b.rect.y = cy + (lh - b.rect.h) * 0.5;
            out.push(b.clone());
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

pub fn hit_test(root: &LayoutBox, x: f32, y: f32) -> Option<HitInfo> {
    for c in root.children.iter().rev() {
        if let Some(h) = hit_test(c, x, y) {
            return Some(h);
        }
    }
    if !root.rect.contains(x, y) {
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
        }),
        BoxKind::Image { link_href, link_node, .. } => Some(HitInfo {
            node: root.node,
            link_href: link_href.clone(),
            link_node: *link_node,
            cursor: if link_href.is_some() { CursorKind::Pointer } else { CursorKind::Default },
            is_input: false,
            is_button: false,
            is_checkbox: false,
        }),
        BoxKind::Input { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: CursorKind::Text,
            is_input: true,
            is_button: false,
            is_checkbox: false,
        }),
        BoxKind::Button { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: CursorKind::Pointer,
            is_input: false,
            is_button: true,
            is_checkbox: false,
        }),
        BoxKind::Checkbox { .. } => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: CursorKind::Pointer,
            is_input: false,
            is_button: false,
            is_checkbox: true,
        }),
        _ => Some(HitInfo {
            node: root.node,
            link_href: None,
            link_node: None,
            cursor: root.style.cursor,
            is_input: false,
            is_button: false,
            is_checkbox: false,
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
        fn measure(&self, text: &str, font_px: f32, _b: bool, _i: bool, _m: bool) -> (f32, f32) {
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
        let (root, total_h) = build_layout(&doc, &styles, 1000.0, 1.0, None, &FixedMetrics);
        assert!(total_h > 60.0);
        let card_id = doc.get_element_by_id("card").unwrap();
        let card = root.children.iter().find(|b| b.node == card_id).unwrap();
        assert!((card.rect.x - 284.0).abs() < 2.0);
        let hit = hit_test(&root, card.rect.x + 120.0, card.rect.y + 30.0);
        assert!(hit.is_some());
    }
}
