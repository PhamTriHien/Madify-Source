use crate::web::html;
use crate::web::url::ParsedUrl;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(pub usize);

#[derive(Clone, Debug)]
pub struct ElemData {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub value: String,
    pub checked: bool,
}

impl ElemData {
    pub fn get_attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn set_attr(&mut self, name: &str, value: &str) {
        let low = name.to_ascii_lowercase();
        if low == "value" {
            self.value = value.to_string();
        }
        if low == "checked" {
            self.checked = true;
        }
        if let Some((_, v)) = self.attrs.iter_mut().find(|(k, _)| *k == low) {
            *v = value.to_string();
        } else {
            self.attrs.push((low, value.to_string()));
        }
    }

    pub fn has_class(&self, cls: &str) -> bool {
        self.get_attr("class")
            .is_some_and(|c| c.split_whitespace().any(|x| x == cls))
    }

    pub fn id(&self) -> Option<&str> {
        self.get_attr("id").filter(|s| !s.is_empty())
    }
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Document,
    Element(ElemData),
    Text(String),
    Comment(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub kind: NodeKind,
}

#[derive(Clone, Debug)]
pub struct Document {
    pub nodes: Vec<Node>,
    pub root: NodeId,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub fn new() -> Self {
        let root = NodeId(0);
        Self {
            nodes: vec![Node {
                parent: None,
                children: Vec::new(),
                kind: NodeKind::Document,
            }],
            root,
        }
    }

    pub fn create_element(&mut self, tag: &str, attrs: Vec<(String, String)>) -> NodeId {
        let mut norm_attrs = Vec::with_capacity(attrs.len());
        let mut value = String::new();
        let mut checked = false;
        for (k, v) in attrs {
            let lk = k.to_ascii_lowercase();
            if lk == "value" {
                value = v.clone();
            } else if lk == "checked" {
                checked = true;
            }
            if let Some((_, existing)) = norm_attrs.iter_mut().find(|(ek, _)| *ek == lk) {
                *existing = v;
            } else {
                norm_attrs.push((lk, v));
            }
        }
        let id = NodeId(self.nodes.len());
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Element(ElemData {
                tag: tag.to_ascii_lowercase(),
                attrs: norm_attrs,
                value,
                checked,
            }),
        });
        id
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Text(text.to_string()),
        });
        id
    }

    pub fn create_comment(&mut self, text: &str) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Comment(text.to_string()),
        });
        id
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || self.is_ancestor(child, parent) {
            return;
        }
        self.detach(child);
        self.nodes[child.0].parent = Some(parent);
        self.nodes[parent.0].children.push(child);
    }

    pub fn remove_node(&mut self, node: NodeId) {
        if node == self.root {
            return;
        }
        self.detach(node);
    }

    pub fn clear_children(&mut self, parent: NodeId) {
        let old = std::mem::take(&mut self.nodes[parent.0].children);
        for c in old {
            self.nodes[c.0].parent = None;
        }
    }

    fn detach(&mut self, child: NodeId) {
        if let Some(old_parent) = self.nodes[child.0].parent.take() {
            self.nodes[old_parent.0].children.retain(|&c| c != child);
        }
    }

    fn is_ancestor(&self, cand: NodeId, mut node: NodeId) -> bool {
        while let Some(p) = self.nodes[node.0].parent {
            if p == cand {
                return true;
            }
            node = p;
        }
        false
    }

    pub fn elem(&self, id: NodeId) -> Option<&ElemData> {
        match &self.nodes.get(id.0)?.kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn elem_mut(&mut self, id: NodeId) -> Option<&mut ElemData> {
        match &mut self.nodes.get_mut(id.0)?.kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn get_attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.elem(id)?.get_attr(name)
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        if let Some(e) = self.elem_mut(id) {
            e.set_attr(name, value);
        }
    }

    pub fn has_class(&self, id: NodeId, cls: &str) -> bool {
        self.elem(id).is_some_and(|e| e.has_class(cls))
    }

    pub fn add_class(&mut self, id: NodeId, cls: &str) {
        let Some(e) = self.elem_mut(id) else { return };
        if e.has_class(cls) {
            return;
        }
        let mut cur = e.get_attr("class").unwrap_or("").to_string();
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(cls);
        e.set_attr("class", &cur);
    }

    pub fn remove_class(&mut self, id: NodeId, cls: &str) {
        let Some(e) = self.elem_mut(id) else { return };
        let Some(cur) = e.get_attr("class") else { return };
        let next: Vec<&str> = cur.split_whitespace().filter(|c| *c != cls).collect();
        e.set_attr("class", &next.join(" "));
    }

    pub fn toggle_class(&mut self, id: NodeId, cls: &str) -> bool {
        if self.has_class(id, cls) {
            self.remove_class(id, cls);
            false
        } else {
            self.add_class(id, cls);
            true
        }
    }

    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_text(id, &mut out);
        out
    }

    fn collect_text(&self, id: NodeId, out: &mut String) {
        match &self.nodes[id.0].kind {
            NodeKind::Text(t) => out.push_str(t),
            NodeKind::Comment(_) => {}
            _ => {
                for &c in &self.nodes[id.0].children {
                    self.collect_text(c, out);
                }
            }
        }
    }

    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        self.clear_children(id);
        if !text.is_empty() {
            let t = self.create_text(text);
            self.append_child(id, t);
        }
    }

    pub fn set_inner_html(&mut self, id: NodeId, markup: &str) {
        self.clear_children(id);
        let frag = html::parse_fragment(markup);
        let roots = frag.nodes[frag.root.0].children.clone();
        for c in roots {
            let cloned = self.import_subtree(&frag, c);
            self.append_child(id, cloned);
        }
    }

    fn import_subtree(&mut self, src: &Document, id: NodeId) -> NodeId {
        let new_id = match &src.nodes[id.0].kind {
            NodeKind::Document => self.create_element("div", Vec::new()),
            NodeKind::Element(e) => {
                let nid = self.create_element(&e.tag, e.attrs.clone());
                if let Some(dst) = self.elem_mut(nid) {
                    dst.value = e.value.clone();
                    dst.checked = e.checked;
                }
                nid
            }
            NodeKind::Text(t) => self.create_text(t),
            NodeKind::Comment(c) => self.create_comment(c),
        };
        for &c in &src.nodes[id.0].children {
            let child = self.import_subtree(src, c);
            self.append_child(new_id, child);
        }
        new_id
    }

    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        for &c in &self.nodes[id.0].children {
            self.serialize_node(c, &mut out);
        }
        out
    }

    pub fn outer_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_node(id, &mut out);
        out
    }

    fn serialize_node(&self, id: NodeId, out: &mut String) {
        match &self.nodes[id.0].kind {
            NodeKind::Document => {
                for &c in &self.nodes[id.0].children {
                    self.serialize_node(c, out);
                }
            }
            NodeKind::Text(t) => escape_html(t, out),
            NodeKind::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeKind::Element(e) => {
                out.push('<');
                out.push_str(&e.tag);
                for (k, v) in &e.attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    escape_attr(v, out);
                    out.push('"');
                }
                out.push('>');
                if !html::is_void_tag(&e.tag) {
                    let raw = matches!(e.tag.as_str(), "script" | "style");
                    for &c in &self.nodes[id.0].children {
                        if raw {
                            if let NodeKind::Text(t) = &self.nodes[c.0].kind {
                                out.push_str(t);
                                continue;
                            }
                        }
                        self.serialize_node(c, out);
                    }
                    out.push_str("</");
                    out.push_str(&e.tag);
                    out.push('>');
                }
            }
        }
    }

    pub fn iter_elements(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if matches!(self.nodes[id.0].kind, NodeKind::Element(_)) {
                out.push(id);
            }
            for &c in self.nodes[id.0].children.iter().rev() {
                stack.push(c);
            }
        }
        out
    }

    pub fn document_element(&self) -> Option<NodeId> {
        self.nodes[self.root.0]
            .children
            .iter()
            .copied()
            .find(|&c| self.elem(c).is_some_and(|e| e.tag == "html"))
            .or_else(|| {
                self.nodes[self.root.0]
                    .children
                    .iter()
                    .copied()
                    .find(|&c| self.elem(c).is_some())
            })
    }

    pub fn find_first_tag(&self, tag: &str) -> Option<NodeId> {
        self.iter_elements(self.root)
            .into_iter()
            .find(|&id| self.elem(id).is_some_and(|e| e.tag.eq_ignore_ascii_case(tag)))
    }

    pub fn head(&self) -> Option<NodeId> {
        self.find_first_tag("head")
    }

    pub fn body(&self) -> Option<NodeId> {
        self.find_first_tag("body")
            .or_else(|| self.document_element())
    }

    pub fn title(&self) -> String {
        self.find_first_tag("title")
            .map(|id| self.text_content(id).split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
    }

    pub fn set_title(&mut self, text: &str) {
        if let Some(id) = self.find_first_tag("title") {
            self.set_text_content(id, text);
            return;
        }
        let parent = self.head().or_else(|| self.document_element()).unwrap_or(self.root);
        let t = self.create_element("title", Vec::new());
        self.set_text_content(t, text);
        self.append_child(parent, t);
    }

    pub fn favicon_urls(&self, base: &ParsedUrl) -> Vec<String> {
        let mut out = Vec::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "link" {
                continue;
            }
            let rel = e.get_attr("rel").unwrap_or("").to_ascii_lowercase();
            if rel.split_whitespace().any(|r| r == "icon") || rel.starts_with("apple-touch-icon") {
                if let Some(href) = e.get_attr("href").filter(|h| !h.is_empty()) {
                    if !href.to_ascii_lowercase().ends_with(".svg") {
                        if let Some(u) = base.resolve(href) {
                            out.push(u.raw);
                        }
                    }
                }
            }
        }
        out
    }

    pub fn stylesheet_urls(&self, base: &ParsedUrl) -> Vec<String> {
        let mut out = Vec::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "link" {
                continue;
            }
            let rel = e.get_attr("rel").unwrap_or("").to_ascii_lowercase();
            if rel.split_whitespace().any(|r| r == "stylesheet") {
                if let Some(href) = e.get_attr("href").filter(|h| !h.is_empty()) {
                    if let Some(u) = base.resolve(href) {
                        out.push(u.raw);
                    }
                }
            }
        }
        out
    }

    pub fn inline_styles(&self) -> Vec<String> {
        let mut out = Vec::new();
        for id in self.iter_elements(self.root) {
            if self.elem(id).is_some_and(|e| e.tag == "style") {
                out.push(self.text_content(id));
            }
        }
        out
    }

    pub fn scripts(&self, base: &ParsedUrl) -> Vec<(Option<String>, String)> {
        let mut out = Vec::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "script" {
                continue;
            }
            let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
            if !kind.is_empty()
                && !matches!(
                    kind.as_str(),
                    "text/javascript" | "application/javascript" | "module"
                )
            {
                continue;
            }
            if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
                if let Some(u) = base.resolve(src) {
                    out.push((Some(u.raw), String::new()));
                }
            } else {
                let code = self.text_content(id);
                if !code.trim().is_empty() {
                    out.push((None, code));
                }
            }
        }
        out
    }

    pub fn get_element_by_id(&self, id_str: &str) -> Option<NodeId> {
        self.iter_elements(self.root)
            .into_iter()
            .find(|&n| self.elem(n).and_then(ElemData::id) == Some(id_str))
    }

    pub fn query_selector(&self, scope: NodeId, selector: &str) -> Option<NodeId> {
        self.query_selector_all(scope, selector).into_iter().next()
    }

    pub fn query_selector_all(&self, scope: NodeId, selector: &str) -> Vec<NodeId> {
        let groups: Vec<Vec<(Option<char>, SimpleCompound)>> = selector
            .split(',')
            .filter_map(|g| {
                let chain = parse_selector_chain(g.trim());
                (!chain.is_empty()).then_some(chain)
            })
            .collect();
        if groups.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for id in self.iter_elements(scope) {
            if id == scope && matches!(self.nodes[scope.0].kind, NodeKind::Element(_)) {
                continue;
            }
            if groups.iter().any(|chain| self.matches_chain(id, chain)) {
                out.push(id);
            }
        }
        out
    }

    pub fn matches_selector(&self, id: NodeId, selector: &str) -> bool {
        selector.split(',').any(|g| {
            let chain = parse_selector_chain(g.trim());
            !chain.is_empty() && self.matches_chain(id, &chain)
        })
    }

    fn matches_chain(&self, id: NodeId, chain: &[(Option<char>, SimpleCompound)]) -> bool {
        let Some((_, last)) = chain.last() else { return false };
        if !self.matches_compound(id, last) {
            return false;
        }
        let mut cur = id;
        for idx in (0..chain.len() - 1).rev() {
            let comb = chain[idx + 1].0.unwrap_or(' ');
            let target = &chain[idx].1;
            if comb == '>' {
                let Some(p) = self.nodes[cur.0].parent else { return false };
                if !self.matches_compound(p, target) {
                    return false;
                }
                cur = p;
            } else {
                let mut found = None;
                let mut p = self.nodes[cur.0].parent;
                while let Some(anc) = p {
                    if self.matches_compound(anc, target) {
                        found = Some(anc);
                        break;
                    }
                    p = self.nodes[anc.0].parent;
                }
                match found {
                    Some(anc) => cur = anc,
                    None => return false,
                }
            }
        }
        true
    }

    fn matches_compound(&self, id: NodeId, comp: &SimpleCompound) -> bool {
        let Some(e) = self.elem(id) else { return false };
        if let Some(tag) = &comp.tag {
            if tag != "*" && !e.tag.eq_ignore_ascii_case(tag) {
                return false;
            }
        }
        if let Some(req_id) = &comp.id {
            if e.id() != Some(req_id.as_str()) {
                return false;
            }
        }
        for cls in &comp.classes {
            if !e.has_class(cls) {
                return false;
            }
        }
        for (attr, op, val) in &comp.attrs {
            let Some(actual) = e.get_attr(attr) else { return false };
            if let (Some(op), Some(want)) = (op.as_deref(), val.as_deref()) {
                let ok = match op {
                    "=" => actual == want,
                    "^=" => actual.starts_with(want),
                    "$=" => actual.ends_with(want),
                    "*=" => actual.contains(want),
                    "~=" => actual.split_whitespace().any(|w| w == want),
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
        }
        true
    }

    pub fn closest_tag(&self, mut id: NodeId, tag: &str) -> Option<NodeId> {
        loop {
            if self.elem(id).is_some_and(|e| e.tag.eq_ignore_ascii_case(tag)) {
                return Some(id);
            }
            id = self.nodes[id.0].parent?;
        }
    }

    pub fn collect_form_data(&self, form: NodeId, submit_btn: Option<NodeId>) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for id in self.iter_elements(form) {
            let Some(e) = self.elem(id) else { continue };
            let Some(name) = e.get_attr("name").filter(|n| !n.is_empty()) else { continue };
            match e.tag.as_str() {
                "input" => {
                    let kind = e.get_attr("type").unwrap_or("text").to_ascii_lowercase();
                    match kind.as_str() {
                        "checkbox" | "radio" => {
                            if e.checked {
                                let v = if e.value.is_empty() { "on" } else { &e.value };
                                out.push((name.to_string(), v.to_string()));
                            }
                        }
                        "submit" | "button" | "reset" | "image" => {
                            if submit_btn == Some(id) {
                                out.push((name.to_string(), e.value.clone()));
                            }
                        }
                        _ => out.push((name.to_string(), e.value.clone())),
                    }
                }
                "textarea" => out.push((name.to_string(), e.value.clone())),
                "button" => {
                    if submit_btn == Some(id) {
                        out.push((name.to_string(), e.value.clone()));
                    }
                }
                "select" => {
                    let mut picked = None;
                    for oid in self.iter_elements(id) {
                        if let Some(oe) = self.elem(oid).filter(|o| o.tag == "option") {
                            if oe.get_attr("selected").is_some() {
                                picked = Some(oe.get_attr("value").map(String::from).unwrap_or_else(|| self.text_content(oid)));
                            }
                        }
                    }
                    if let Some(v) = picked {
                        out.push((name.to_string(), v));
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn collect_text_nodes(&self) -> Vec<(NodeId, String)> {
        let mut out = Vec::new();
        let Some(body) = self.body() else { return out };
        let mut stack = vec![body];
        while let Some(id) = stack.pop() {
            match &self.nodes[id.0].kind {
                NodeKind::Element(e)
                    if matches!(
                        e.tag.as_str(),
                        "script" | "style" | "noscript" | "textarea" | "code" | "pre" | "svg"
                    ) => {}
                NodeKind::Text(t) if t.trim().len() >= 2 => out.push((id, t.clone())),
                _ => {
                    for &c in self.nodes[id.0].children.iter().rev() {
                        stack.push(c);
                    }
                }
            }
        }
        out
    }

    pub fn extract_reader_html(&self, dark: bool) -> Option<String> {
        let body = self.body()?;
        let mut best: Option<(usize, NodeId)> = None;
        for id in self.iter_elements(body) {
            let Some(e) = self.elem(id) else { continue };
            if !matches!(e.tag.as_str(), "article" | "main" | "section" | "div" | "body") {
                continue;
            }
            let score = self
                .iter_elements(id)
                .into_iter()
                .filter(|&p| self.elem(p).is_some_and(|pe| pe.tag == "p"))
                .map(|p| self.text_content(p).trim().len())
                .filter(|&len| len > 20)
                .sum::<usize>();
            let bonus = match e.tag.as_str() {
                "article" => 200,
                "main" => 100,
                _ => 0,
            };
            let total = score + bonus;
            if score >= 80 && best.is_none_or(|(b, _)| total > b) {
                best = Some((total, id));
            }
        }
        let target = best.map(|(_, id)| id).unwrap_or(body);
        let (bg, fg, lk) = if dark {
            ("#15110f", "#e8e3dc", "#ff9a5a")
        } else {
            ("#faf7f2", "#20242c", "#c23a2b")
        };
        let title = self
            .find_first_tag("h1")
            .map(|id| self.text_content(id))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.title());
        let mut escaped_title = String::new();
        escape_html(&title, &mut escaped_title);
        let content = self.inner_html(target);
        Some(format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{escaped_title}</title><style>\
            body{{background:{bg};color:{fg};margin:0;padding:48px 24px 96px;font-family:Georgia,serif;font-size:18px;line-height:1.65;}}\
            main{{max-width:720px;margin:0 auto;}}\
            h1{{font-size:32px;line-height:1.25;margin:0 0 24px;}}\
            a{{color:{lk};}}\
            nav,aside,footer,script,style{{display:none;}}\
            img{{max-width:100%;height:auto;}}\
            </style></head><body><main><h1>{escaped_title}</h1>{content}</main></body></html>"
        ))
    }
}

#[derive(Default, Debug)]
struct SimpleCompound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>, Option<String>)>,
}

fn parse_selector_chain(sel: &str) -> Vec<(Option<char>, SimpleCompound)> {
    let mut out = Vec::new();
    let bytes = sel.as_bytes();
    let mut i = 0;
    let mut pending_comb: Option<char> = None;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            if !out.is_empty() && pending_comb.is_none() {
                pending_comb = Some(' ');
            }
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'>' {
            pending_comb = Some('>');
            i += 1;
            continue;
        }
        let mut comp = SimpleCompound::default();
        let mut matched_any = false;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
            matched_any = true;
            match bytes[i] {
                b'#' => {
                    i += 1;
                    let start = i;
                    while i < bytes.len() && is_ident_char(bytes[i]) {
                        i += 1;
                    }
                    comp.id = Some(sel[start..i].to_string());
                }
                b'.' => {
                    i += 1;
                    let start = i;
                    while i < bytes.len() && is_ident_char(bytes[i]) {
                        i += 1;
                    }
                    comp.classes.push(sel[start..i].to_string());
                }
                b'[' => {
                    i += 1;
                    let name_start = i;
                    while i < bytes.len()
                        && !matches!(bytes[i], b'=' | b'^' | b'$' | b'*' | b'~' | b']')
                    {
                        i += 1;
                    }
                    let attr = sel[name_start..i].trim().to_ascii_lowercase();
                    let (mut op, mut val) = (None, None);
                    if i < bytes.len() && bytes[i] != b']' {
                        let op_start = i;
                        if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                            op = Some(sel[op_start..i + 2].to_string());
                            i += 2;
                        } else if bytes[i] == b'=' {
                            op = Some("=".to_string());
                            i += 1;
                        }
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        let quote = (i < bytes.len() && matches!(bytes[i], b'"' | b'\''))
                            .then(|| bytes[i]);
                        if quote.is_some() {
                            i += 1;
                        }
                        let vstart = i;
                        while i < bytes.len() {
                            if let Some(q) = quote {
                                if bytes[i] == q {
                                    break;
                                }
                            } else if bytes[i] == b']' {
                                break;
                            }
                            i += 1;
                        }
                        val = Some(sel[vstart..i].to_string());
                        if quote.is_some() && i < bytes.len() {
                            i += 1;
                        }
                    }
                    while i < bytes.len() && bytes[i] != b']' {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    if !attr.is_empty() {
                        comp.attrs.push((attr, op, val));
                    }
                }
                b':' => {
                    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                }
                _ => {
                    let start = i;
                    while i < bytes.len()
                        && (is_ident_char(bytes[i]) || bytes[i] == b'*')
                    {
                        i += 1;
                    }
                    if i > start {
                        comp.tag = Some(sel[start..i].to_ascii_lowercase());
                    } else {
                        i += 1;
                    }
                }
            }
        }
        if matched_any {
            out.push((pending_comb.take(), comp));
        }
    }
    out
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

fn escape_html(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dom_queries_mutation_and_forms() {
        let mut doc = html::parse_html(
            r#"<html><head><title>Test Page</title>
            <link rel="icon" href="/fav.png">
            <link rel="stylesheet" href="site.css"></head>
            <body><div id="app" class="wrap"><p class="lead">Hello</p>
            <form action="/search"><input name="q" value="rust"><input type="checkbox" name="opt" value="1" checked></form>
            </div></body></html>"#,
        );
        assert_eq!(doc.title(), "Test Page");
        let base = ParsedUrl::parse("https://example.com/dir/index.html").unwrap();
        assert_eq!(doc.favicon_urls(&base), vec!["https://example.com/fav.png"]);
        assert_eq!(doc.stylesheet_urls(&base), vec!["https://example.com/dir/site.css"]);

        let app = doc.get_element_by_id("app").unwrap();
        assert_eq!(doc.query_selector_all(doc.root, "div.wrap > p.lead").len(), 1);
        assert_eq!(doc.query_selector_all(doc.root, "[name=\"q\"]").len(), 1);

        let form = doc.query_selector(doc.root, "form").unwrap();
        assert_eq!(
            doc.collect_form_data(form, None),
            vec![("q".into(), "rust".into()), ("opt".into(), "1".into())]
        );

        let span = doc.create_element("span", vec![("class".into(), "badge".into())]);
        doc.set_text_content(span, "OK");
        doc.append_child(app, span);
        assert!(doc.text_content(app).contains("OK"));
        assert!(doc.inner_html(app).contains("<span class=\"badge\">OK</span>"));
    }
}
