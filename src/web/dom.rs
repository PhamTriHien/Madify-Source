use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use crate::web::html;
use crate::web::url::ParsedUrl;

pub const MAX_MUTATIONS: usize = 4096;
const MAX_DOM_REC_DEPTH: usize = 256;
const MAX_SEL_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(pub usize);

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct AtomId(pub u32);

impl AtomId {
    #[allow(dead_code)]
    pub const NONE: Self = Self(0);
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct AtomTable {
    map: HashMap<Arc<str>, AtomId>,
    strings: Vec<Arc<str>>,
}

#[allow(dead_code)]
impl AtomTable {
    pub fn intern(&mut self, s: &str) -> AtomId {
        if s.is_empty() {
            return AtomId::NONE;
        }
        if let Some(&id) = self.map.get(s) {
            return id;
        }
        let id = AtomId((self.strings.len() + 1) as u32);
        let shared: Arc<str> = Arc::from(s);
        self.strings.push(Arc::clone(&shared));
        self.map.insert(shared, id);
        id
    }

    pub fn intern_ascii_lower(&mut self, s: &str) -> AtomId {
        if s.bytes().all(|b| !b.is_ascii_uppercase()) {
            self.intern(s)
        } else {
            let low = s.to_ascii_lowercase();
            self.intern(&low)
        }
    }

    pub fn get(&self, s: &str) -> Option<AtomId> {
        self.map.get(s).copied()
    }

    pub fn as_str(&self, id: AtomId) -> &str {
        id.0.checked_sub(1)
            .and_then(|idx| self.strings.get(idx as usize))
            .map(AsRef::as_ref)
            .unwrap_or("")
    }
}

#[allow(dead_code)]
pub const DIRTY_STYLE: u8 = 1 << 0;
#[allow(dead_code)]
pub const DIRTY_SUBTREE_STYLE: u8 = 1 << 1;
#[allow(dead_code)]
pub const DIRTY_CHILD_STYLE: u8 = 1 << 2;
#[allow(dead_code)]
pub const DIRTY_LAYOUT: u8 = 1 << 3;
#[allow(dead_code)]
pub const DIRTY_CHILD_LAYOUT: u8 = 1 << 4;
#[allow(dead_code)]
pub const DIRTY_PAINT: u8 = 1 << 5;

const DIRTY_INITIAL: u8 = DIRTY_STYLE | DIRTY_LAYOUT | DIRTY_PAINT;

#[allow(dead_code)]
pub const SEL_FLAG_SIBLING: u16 = 1 << 0;
#[allow(dead_code)]
pub const SEL_FLAG_POSITIONAL: u16 = 1 << 1;
#[allow(dead_code)]
pub const SEL_FLAG_HAS: u16 = 1 << 2;
#[allow(dead_code)]
pub const SEL_FLAG_EMPTY: u16 = 1 << 3;
#[allow(dead_code)]
pub const SEL_FLAG_STATE: u16 = 1 << 4;
#[allow(dead_code)]
pub const SEL_FLAG_HOST: u16 = 1 << 5;

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StyleInval {
    Class(NodeId, String),
    Id(NodeId, String),
    Attr(NodeId, String),
    SelfOnly(NodeId),
    Tree(NodeId),
    FullRestyle,
}

#[allow(dead_code)]
pub fn bloom_hash_feature(prefix: u8, s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    h ^= prefix as u64;
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    for b in s.bytes() {
        h ^= b.to_ascii_lowercase() as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (1u64 << (h & 63)) | (1u64 << ((h >> 6) & 63))
}

#[allow(dead_code)]
pub fn compute_elem_bloom(e: &ElemData) -> u64 {
    let mut bits = 0u64;
    if !e.tag.is_empty() {
        bits |= bloom_hash_feature(b'T', &e.tag);
    }
    if let Some(id) = e.id() {
        bits |= bloom_hash_feature(b'#', id);
    }
    if let Some(cls_attr) = e.get_attr("class") {
        for cls in cls_attr.split_whitespace() {
            bits |= bloom_hash_feature(b'.', cls);
        }
    }
    for (k, _) in &e.attrs {
        if !k.is_empty() {
            bits |= bloom_hash_feature(b'[', k);
        }
    }
    bits
}

#[derive(Clone, Debug)]
pub struct ElemData {
    pub tag: String,
    pub ns: Option<String>,
    pub attrs: Vec<(String, String)>,
    pub value: String,
    pub checked: bool,
    pub selected_option: Option<NodeId>,
    #[allow(dead_code)]
    pub tag_atom: AtomId,
    #[allow(dead_code)]
    pub id_atom: Option<AtomId>,
    #[allow(dead_code)]
    pub class_atoms: Vec<AtomId>,
    #[allow(dead_code)]
    pub elem_bloom: u64,
}

impl ElemData {
    pub fn get_attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[allow(dead_code)]
    pub fn sync_bloom(&mut self) {
        self.elem_bloom = compute_elem_bloom(self);
    }

    pub fn set_attr(&mut self, name: &str, value: &str) {
        let low = name.to_ascii_lowercase();
        if low == "value" {
            self.value = value.to_string();
        }
        if low == "checked" {
            self.checked = true;
        }
        if let Some((_, v)) = self.attrs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(&low)) {
            *v = value.to_string();
        } else {
            self.attrs.push((low, value.to_string()));
        }
        self.sync_bloom();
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
pub struct ScriptTag {
    pub src: Option<String>,
    pub code: String,
    pub is_module: bool,
    pub is_defer: bool,
    pub is_async: bool,
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Document,
    Fragment,
    ShadowRoot { host: NodeId, open: bool },
    Element(Box<ElemData>),
    Text(String),
    Comment(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub kind: NodeKind,
    pub shadow_root: Option<NodeId>,
    #[allow(dead_code)]
    pub dirty: u8,
}

#[derive(Clone, Debug)]
pub enum DomMutation {
    ChildList {
        target: NodeId,
        added: Vec<NodeId>,
        removed: Vec<NodeId>,
        prev_sibling: Option<NodeId>,
        next_sibling: Option<NodeId>,
    },
    Attributes {
        target: NodeId,
        name: String,
        old_value: Option<String>,
    },
    CharacterData {
        target: NodeId,
        old_value: String,
    },
}

#[derive(Clone, Debug)]
pub struct CanvasBuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl CanvasBuffer {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        Self {
            width: w,
            height: h,
            pixels: vec![0; (w as usize) * (h as usize)],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedFile {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormFieldValue {
    Text(String),
    File(SelectedFile),
}

#[derive(Clone, Debug)]
pub struct Document {
    pub nodes: Vec<Node>,
    pub root: NodeId,
    pub mutation_ver: u64,
    pub mutations: Vec<DomMutation>,
    pub mutation_logging: bool,
    pub canvases: HashMap<NodeId, CanvasBuffer>,
    pub file_inputs: HashMap<NodeId, Vec<SelectedFile>>,
    pub template_contents: HashMap<NodeId, NodeId>,
    pub defined_custom_tags: HashSet<String>,
    pub doc_adopted_sheets: Vec<Arc<RwLock<String>>>,
    pub shadow_adopted_sheets: HashMap<NodeId, Vec<Arc<RwLock<String>>>>,
    pub adopted_sheets_ver: u64,
    #[allow(dead_code)]
    pub atoms: AtomTable,
    #[allow(dead_code)]
    pub pending_style_invals: Vec<StyleInval>,
    #[allow(dead_code)]
    pub full_restyle_needed: bool,
    #[allow(dead_code)]
    pub generations: Vec<u32>,
    #[allow(dead_code)]
    pub free_list: Vec<usize>,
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
                shadow_root: None,
                dirty: DIRTY_INITIAL,
            }],
            root,
            mutation_ver: 0,
            mutations: Vec::new(),
            mutation_logging: false,
            canvases: HashMap::new(),
            file_inputs: HashMap::new(),
            template_contents: HashMap::new(),
            defined_custom_tags: HashSet::new(),
            doc_adopted_sheets: Vec::new(),
            shadow_adopted_sheets: HashMap::new(),
            adopted_sheets_ver: 0,
            atoms: AtomTable::default(),
            pending_style_invals: Vec::new(),
            full_restyle_needed: true,
            generations: vec![0],
            free_list: Vec::new(),
        }
    }

    fn alloc_node(&mut self, kind: NodeKind) -> NodeId {
        let node = Node {
            parent: None,
            children: Vec::new(),
            kind,
            shadow_root: None,
            dirty: DIRTY_INITIAL,
        };
        if let Some(idx) = self.free_list.pop() {
            if idx < self.nodes.len() {
                self.nodes[idx] = node;
                return NodeId(idx);
            }
        }
        let idx = self.nodes.len();
        self.nodes.push(node);
        self.generations.push(0);
        NodeId(idx)
    }

    #[allow(dead_code)]
    pub fn sync_elem_atoms(&mut self, id: NodeId) {
        let Some(node) = self.nodes.get_mut(id.0) else {
            return;
        };
        let NodeKind::Element(e) = &mut node.kind else {
            return;
        };
        e.tag_atom = self.atoms.intern_ascii_lower(&e.tag);
        let id_str = e
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("id"))
            .map(|(_, v)| v.as_str())
            .filter(|s| !s.is_empty());
        e.id_atom = id_str.map(|s| self.atoms.intern(s));
        e.class_atoms.clear();
        if let Some((_, cls_attr)) = e
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("class"))
        {
            for cls in cls_attr.split_whitespace() {
                let atom = self.atoms.intern(cls);
                if !e.class_atoms.contains(&atom) {
                    e.class_atoms.push(atom);
                }
            }
        }
        e.elem_bloom = compute_elem_bloom(e);
    }

    fn parent_or_shadow_host(&self, id: NodeId) -> Option<NodeId> {
        let node = self.nodes.get(id.0)?;
        if let Some(p) = node.parent {
            return Some(p);
        }
        match node.kind {
            NodeKind::ShadowRoot { host, .. } => Some(host),
            _ => None,
        }
    }

    pub(crate) fn owning_shadow_root(&self, mut id: NodeId) -> Option<(NodeId, NodeId)> {
        let mut steps = 0usize;
        while steps < self.nodes.len() {
            steps += 1;
            let node = self.nodes.get(id.0)?;
            if let NodeKind::ShadowRoot { host, .. } = node.kind {
                return Some((id, host));
            }
            id = node.parent?;
        }
        None
    }

    fn shadow_host_of_node(&self, id: NodeId) -> Option<NodeId> {
        self.owning_shadow_root(id).map(|(_, host)| host)
    }

    #[allow(dead_code)]
    pub fn mark_style_dirty(&mut self, id: NodeId) {
        let Some(node) = self.nodes.get_mut(id.0) else {
            return;
        };
        node.dirty |= DIRTY_STYLE | DIRTY_PAINT;
        let mut cur = self.parent_or_shadow_host(id);
        while let Some(p) = cur {
            let Some(pn) = self.nodes.get_mut(p.0) else {
                break;
            };
            if (pn.dirty & DIRTY_CHILD_STYLE) != 0 {
                break;
            }
            pn.dirty |= DIRTY_CHILD_STYLE;
            cur = self.parent_or_shadow_host(p);
        }
    }

    #[allow(dead_code)]
    pub fn mark_subtree_style_dirty(&mut self, id: NodeId) {
        let Some(node) = self.nodes.get_mut(id.0) else {
            return;
        };
        node.dirty |= DIRTY_SUBTREE_STYLE | DIRTY_STYLE | DIRTY_PAINT;
        let mut cur = self.parent_or_shadow_host(id);
        while let Some(p) = cur {
            let Some(pn) = self.nodes.get_mut(p.0) else {
                break;
            };
            if (pn.dirty & DIRTY_CHILD_STYLE) != 0 {
                break;
            }
            pn.dirty |= DIRTY_CHILD_STYLE;
            cur = self.parent_or_shadow_host(p);
        }
    }

    #[allow(dead_code)]
    pub fn mark_layout_dirty(&mut self, id: NodeId) {
        let Some(node) = self.nodes.get_mut(id.0) else {
            return;
        };
        node.dirty |= DIRTY_LAYOUT | DIRTY_PAINT;
        let mut cur = self.parent_or_shadow_host(id);
        while let Some(p) = cur {
            let Some(pn) = self.nodes.get_mut(p.0) else {
                break;
            };
            if (pn.dirty & DIRTY_CHILD_LAYOUT) != 0 {
                break;
            }
            pn.dirty |= DIRTY_CHILD_LAYOUT;
            cur = self.parent_or_shadow_host(p);
        }
    }

    #[allow(dead_code)]
    pub fn mark_paint_dirty(&mut self, id: NodeId) {
        if let Some(node) = self.nodes.get_mut(id.0) {
            node.dirty |= DIRTY_PAINT;
        }
    }

    #[allow(dead_code)]
    pub fn record_style_inval(&mut self, inval: StyleInval) {
        if self.full_restyle_needed {
            return;
        }
        if matches!(inval, StyleInval::FullRestyle) || self.pending_style_invals.len() >= 256 {
            self.full_restyle_needed = true;
            self.pending_style_invals.clear();
        } else {
            self.pending_style_invals.push(inval);
        }
    }

    #[allow(dead_code)]
    pub fn clear_style_dirty_all(&mut self) {
        let mask = !(DIRTY_STYLE | DIRTY_SUBTREE_STYLE | DIRTY_CHILD_STYLE);
        for node in &mut self.nodes {
            node.dirty &= mask;
        }
        self.pending_style_invals.clear();
        self.full_restyle_needed = false;
    }

    pub fn mark_custom_tag_defined(&mut self, tag: &str) {
        let low = tag.to_ascii_lowercase();
        if self.defined_custom_tags.insert(low) {
            self.record_style_inval(StyleInval::FullRestyle);
            self.mark_subtree_style_dirty(self.root);
            self.mutation_ver = self.mutation_ver.wrapping_add(1);
        }
    }

    pub fn bump_adopted_sheets_ver(&mut self) {
        self.adopted_sheets_ver = self.adopted_sheets_ver.wrapping_add(1);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        self.record_style_inval(StyleInval::FullRestyle);
        self.mark_subtree_style_dirty(self.root);
    }

    pub fn set_doc_adopted_sheets(&mut self, sheets: Vec<Arc<RwLock<String>>>) {
        self.doc_adopted_sheets = sheets;
        self.bump_adopted_sheets_ver();
    }

    pub fn set_shadow_adopted_sheets(&mut self, sr: NodeId, sheets: Vec<Arc<RwLock<String>>>) {
        let host = match self.nodes.get(sr.0).map(|n| &n.kind) {
            Some(NodeKind::ShadowRoot { host, .. }) => *host,
            _ => return,
        };
        if sheets.is_empty() {
            self.shadow_adopted_sheets.remove(&sr);
        } else {
            self.shadow_adopted_sheets.insert(sr, sheets);
        }
        self.adopted_sheets_ver = self.adopted_sheets_ver.wrapping_add(1);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        self.record_style_inval(StyleInval::Tree(host));
        self.mark_subtree_style_dirty(sr);
        self.mark_style_dirty(host);
    }

    #[allow(dead_code)]
    pub fn clear_layout_dirty_all(&mut self) {
        let mask = !(DIRTY_LAYOUT | DIRTY_CHILD_LAYOUT);
        for node in &mut self.nodes {
            node.dirty &= mask;
        }
    }

    #[allow(dead_code)]
    pub fn node_generation(&self, id: NodeId) -> u32 {
        self.generations.get(id.0).copied().unwrap_or(0)
    }

    #[allow(dead_code)]
    pub fn recycle_detached_subtree(&mut self, root: NodeId) -> usize {
        if root == self.root || root.0 >= self.nodes.len() {
            return 0;
        }
        if self.nodes[root.0].parent.is_some() {
            return 0;
        }
        if let NodeKind::ShadowRoot { host, .. } = self.nodes[root.0].kind {
            if self.nodes.get(host.0).and_then(|n| n.shadow_root) == Some(root) {
                return 0;
            }
        }
        if self.free_list.contains(&root.0) {
            return 0;
        }
        let mut count = 0usize;
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            if cur == self.root || cur.0 >= self.nodes.len() {
                continue;
            }
            let kids = std::mem::take(&mut self.nodes[cur.0].children);
            for c in kids {
                stack.push(c);
            }
            if let Some(sr) = self.nodes[cur.0].shadow_root.take() {
                stack.push(sr);
            }
            if let Some(frag) = self.template_contents.remove(&cur) {
                stack.push(frag);
            }
            self.canvases.remove(&cur);
            self.file_inputs.remove(&cur);
            if cur.0 < self.generations.len() {
                self.generations[cur.0] = self.generations[cur.0].wrapping_add(1);
            }
            self.nodes[cur.0] = Node {
                parent: None,
                children: Vec::new(),
                kind: NodeKind::Comment(String::new()),
                shadow_root: None,
                dirty: 0,
            };
            self.free_list.push(cur.0);
            count += 1;
        }
        count
    }

    pub fn template_content_id(&mut self, tmpl_id: NodeId) -> NodeId {
        if let Some(&frag) = self.template_contents.get(&tmpl_id) {
            return frag;
        }
        let frag = self.create_document_fragment();
        if tmpl_id.0 < self.nodes.len() {
            let existing = std::mem::take(&mut self.nodes[tmpl_id.0].children);
            for cid in existing {
                if cid.0 < self.nodes.len() {
                    self.nodes[cid.0].parent = Some(frag);
                    self.nodes[frag.0].children.push(cid);
                }
            }
        }
        self.template_contents.insert(tmpl_id, frag);
        frag
    }

    fn record_mutation(&mut self, rec: DomMutation) {
        if self.mutation_logging && self.mutations.len() < MAX_MUTATIONS {
            self.mutations.push(rec);
        }
    }

    pub fn create_document_fragment(&mut self) -> NodeId {
        self.alloc_node(NodeKind::Fragment)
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
        let id = self.alloc_node(NodeKind::Element(Box::new(ElemData {
            tag: tag.to_ascii_lowercase(),
            ns: None,
            attrs: norm_attrs,
            value,
            checked,
            selected_option: None,
            tag_atom: AtomId::NONE,
            id_atom: None,
            class_atoms: Vec::new(),
            elem_bloom: 0,
        })));
        self.sync_elem_atoms(id);
        id
    }

    pub fn create_element_ns(&mut self, ns: Option<&str>, tag: &str) -> NodeId {
        let ns_opt = ns.filter(|s| !s.is_empty()).map(str::to_string);
        let stored_tag = if ns_opt.is_some() {
            tag.to_string()
        } else {
            tag.to_ascii_lowercase()
        };
        let id = self.alloc_node(NodeKind::Element(Box::new(ElemData {
            tag: stored_tag,
            ns: ns_opt,
            attrs: Vec::new(),
            value: String::new(),
            checked: false,
            selected_option: None,
            tag_atom: AtomId::NONE,
            id_atom: None,
            class_atoms: Vec::new(),
            elem_bloom: 0,
        })));
        self.sync_elem_atoms(id);
        id
    }

    pub fn attach_shadow(&mut self, host: NodeId, open: bool) -> Option<NodeId> {
        let node = self.nodes.get(host.0)?;
        if !matches!(node.kind, NodeKind::Element(_)) || node.shadow_root.is_some() {
            return None;
        }
        let sr_id = self.alloc_node(NodeKind::ShadowRoot { host, open });
        self.nodes[host.0].shadow_root = Some(sr_id);
        self.record_style_inval(StyleInval::Tree(host));
        self.mark_style_dirty(sr_id);
        self.mark_style_dirty(host);
        self.mark_layout_dirty(sr_id);
        self.mark_layout_dirty(host);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        Some(sr_id)
    }

    pub fn shadow_root_of(&self, id: NodeId) -> Option<(NodeId, bool)> {
        let sr_id = self.nodes.get(id.0)?.shadow_root?;
        match self.nodes.get(sr_id.0)?.kind {
            NodeKind::ShadowRoot { open, .. } => Some((sr_id, open)),
            _ => None,
        }
    }

    fn find_first_slot_in_shadow(&self, sr: NodeId, slot_name: &str) -> Option<NodeId> {
        let sr_node = self.nodes.get(sr.0)?;
        if !matches!(sr_node.kind, NodeKind::ShadowRoot { .. }) {
            return None;
        }
        let mut stack = Vec::new();
        for &c in sr_node.children.iter().rev() {
            stack.push(c);
        }
        while let Some(id) = stack.pop() {
            let Some(n) = self.nodes.get(id.0) else {
                continue;
            };
            let is_inert = match &n.kind {
                NodeKind::Element(e) => {
                    if e.tag == "slot" && e.get_attr("name").unwrap_or("") == slot_name {
                        return Some(id);
                    }
                    matches!(e.tag.as_str(), "template" | "noscript")
                }
                _ => false,
            };
            if !is_inert {
                for &c in n.children.iter().rev() {
                    stack.push(c);
                }
            }
        }
        None
    }

    #[allow(dead_code)]
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let slot_name = match &self.nodes.get(node.0)?.kind {
            NodeKind::Element(e) => e.get_attr("slot").unwrap_or(""),
            NodeKind::Text(_) => "",
            _ => return None,
        };
        let host = self.parent_of(node)?;
        let sr = self.nodes.get(host.0)?.shadow_root?;
        self.find_first_slot_in_shadow(sr, slot_name)
    }

    #[allow(dead_code)]
    pub fn assigned_nodes(&self, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        self.assigned_nodes_inner(slot, flatten, 0)
    }

    fn assigned_nodes_inner(&self, slot: NodeId, flatten: bool, depth: usize) -> Vec<NodeId> {
        let Some(se) = self.elem(slot) else {
            return Vec::new();
        };
        if se.tag != "slot" {
            return Vec::new();
        }
        let Some((sr, host)) = self.owning_shadow_root(slot) else {
            return Vec::new();
        };
        let slot_name = se.get_attr("name").unwrap_or("");
        let mut assigned = Vec::new();
        if self.find_first_slot_in_shadow(sr, slot_name) == Some(slot) {
            if let Some(host_node) = self.nodes.get(host.0) {
                for &child in &host_node.children {
                    let child_slot = match self.nodes.get(child.0).map(|n| &n.kind) {
                        Some(NodeKind::Element(e)) => Some(e.get_attr("slot").unwrap_or("")),
                        Some(NodeKind::Text(_)) => Some(""),
                        _ => None,
                    };
                    if child_slot == Some(slot_name) {
                        assigned.push(child);
                    }
                }
            }
        }
        if !flatten {
            return assigned;
        }
        let slottables: Vec<NodeId> = if assigned.is_empty() {
            self.nodes[slot.0]
                .children
                .iter()
                .copied()
                .filter(|&c| {
                    matches!(
                        self.nodes.get(c.0).map(|n| &n.kind),
                        Some(NodeKind::Element(_) | NodeKind::Text(_))
                    )
                })
                .collect()
        } else {
            assigned
        };
        let mut out = Vec::with_capacity(slottables.len());
        for node in slottables {
            let is_shadow_slot = self.elem(node).is_some_and(|e| e.tag == "slot")
                && self.owning_shadow_root(node).is_some();
            if is_shadow_slot && depth < 16 {
                out.extend(self.assigned_nodes_inner(node, true, depth + 1));
            } else {
                out.push(node);
            }
        }
        out
    }

    #[allow(dead_code)]
    pub fn assigned_elements(&self, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        self.assigned_nodes(slot, flatten)
            .into_iter()
            .filter(|&id| {
                matches!(
                    self.nodes.get(id.0).map(|n| &n.kind),
                    Some(NodeKind::Element(_))
                )
            })
            .collect()
    }

    #[allow(dead_code)]
    pub fn matches_part(&self, id: NodeId, part_spec: &str) -> bool {
        let Some(e) = self.elem(id) else {
            return false;
        };
        let Some(attr) = e.get_attr("part") else {
            return false;
        };
        let mut has_req = false;
        for req in part_spec.split_whitespace() {
            has_req = true;
            if !attr.split_whitespace().any(|tok| tok == req) {
                return false;
            }
        }
        has_req
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeKind::Text(text.to_string()))
    }

    pub fn create_comment(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeKind::Comment(text.to_string()))
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || self.is_ancestor(child, parent) {
            return;
        }
        if matches!(self.nodes[child.0].kind, NodeKind::Fragment) {
            let kids = std::mem::take(&mut self.nodes[child.0].children);
            for k in kids {
                self.nodes[k.0].parent = None;
                self.append_child(parent, k);
            }
            return;
        }
        if let Some((old_parent, prev, next)) = self.detach(child) {
            self.record_style_inval(StyleInval::Tree(old_parent));
            self.mark_style_dirty(old_parent);
            self.mark_layout_dirty(old_parent);
            self.record_mutation(DomMutation::ChildList {
                target: old_parent,
                added: Vec::new(),
                removed: vec![child],
                prev_sibling: prev,
                next_sibling: next,
            });
        }
        let prev_sibling = self.nodes[parent.0].children.last().copied();
        self.nodes[child.0].parent = Some(parent);
        self.nodes[parent.0].children.push(child);
        self.record_style_inval(StyleInval::Tree(parent));
        self.mark_style_dirty(child);
        self.mark_style_dirty(parent);
        self.mark_layout_dirty(child);
        self.mark_layout_dirty(parent);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        self.record_mutation(DomMutation::ChildList {
            target: parent,
            added: vec![child],
            removed: Vec::new(),
            prev_sibling,
            next_sibling: None,
        });
    }

    pub fn insert_before(&mut self, parent: NodeId, new_child: NodeId, ref_child: Option<NodeId>) {
        if parent == new_child || self.is_ancestor(new_child, parent) {
            return;
        }
        if matches!(self.nodes[new_child.0].kind, NodeKind::Fragment) {
            let kids = std::mem::take(&mut self.nodes[new_child.0].children);
            for k in kids {
                self.nodes[k.0].parent = None;
                self.insert_before(parent, k, ref_child);
            }
            return;
        }
        let Some(ref_id) = ref_child else {
            self.append_child(parent, new_child);
            return;
        };
        if let Some(pos) = self.nodes[parent.0].children.iter().position(|&c| c == ref_id) {
            if let Some((old_parent, prev, next)) = self.detach(new_child) {
                self.record_style_inval(StyleInval::Tree(old_parent));
                self.mark_style_dirty(old_parent);
                self.mark_layout_dirty(old_parent);
                self.record_mutation(DomMutation::ChildList {
                    target: old_parent,
                    added: Vec::new(),
                    removed: vec![new_child],
                    prev_sibling: prev,
                    next_sibling: next,
                });
            }
            let adj_pos = self.nodes[parent.0]
                .children
                .iter()
                .position(|&c| c == ref_id)
                .unwrap_or(pos);
            let prev_sibling = adj_pos
                .checked_sub(1)
                .and_then(|i| self.nodes[parent.0].children.get(i).copied());
            let next_sibling = self.nodes[parent.0].children.get(adj_pos).copied();
            self.nodes[new_child.0].parent = Some(parent);
            self.nodes[parent.0].children.insert(adj_pos, new_child);
            self.record_style_inval(StyleInval::Tree(parent));
            self.mark_style_dirty(new_child);
            self.mark_style_dirty(parent);
            self.mark_layout_dirty(new_child);
            self.mark_layout_dirty(parent);
            self.mutation_ver = self.mutation_ver.wrapping_add(1);
            self.record_mutation(DomMutation::ChildList {
                target: parent,
                added: vec![new_child],
                removed: Vec::new(),
                prev_sibling,
                next_sibling,
            });
        } else {
            self.append_child(parent, new_child);
        }
    }

    pub fn replace_child(&mut self, parent: NodeId, new_child: NodeId, old_child: NodeId) {
        if old_child == new_child {
            return;
        }
        self.insert_before(parent, new_child, Some(old_child));
        if self.nodes[old_child.0].parent == Some(parent) {
            self.remove_node(old_child);
        }
    }

    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> NodeId {
        self.clone_node_inner(id, deep, 0)
    }

    fn clone_node_inner(&mut self, id: NodeId, deep: bool, depth: usize) -> NodeId {
        let new_id = match self.nodes[id.0].kind.clone() {
            NodeKind::Document | NodeKind::Fragment | NodeKind::ShadowRoot { .. } => {
                self.create_document_fragment()
            }
            NodeKind::Element(e) => {
                if let Some(ns) = e.ns.as_deref() {
                    let nid = self.create_element_ns(Some(ns), &e.tag);
                    if let Some(dst) = self.elem_mut(nid) {
                        dst.attrs = e.attrs;
                        dst.value = e.value;
                        dst.checked = e.checked;
                    }
                    self.sync_elem_atoms(nid);
                    nid
                } else {
                    let nid = self.create_element(&e.tag, e.attrs);
                    if let Some(dst) = self.elem_mut(nid) {
                        dst.value = e.value;
                        dst.checked = e.checked;
                    }
                    nid
                }
            }
            NodeKind::Text(t) => self.create_text(&t),
            NodeKind::Comment(c) => self.create_comment(&c),
        };
        if deep && depth < MAX_DOM_REC_DEPTH {
            let kids = self.nodes[id.0].children.clone();
            for c in kids {
                let cloned = self.clone_node_inner(c, true, depth + 1);
                self.append_child(new_id, cloned);
            }
            if let Some(&src_frag) = self.template_contents.get(&id) {
                let dst_frag = self.template_content_id(new_id);
                let frag_kids = self.nodes[src_frag.0].children.clone();
                for c in frag_kids {
                    let cloned = self.clone_node_inner(c, true, depth + 1);
                    self.append_child(dst_frag, cloned);
                }
            }
        }
        new_id
    }

    pub fn parent_of(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(id.0)?.parent
    }

    pub fn children_of(&self, id: NodeId) -> Vec<NodeId> {
        self.nodes
            .get(id.0)
            .map(|n| n.children.clone())
            .unwrap_or_default()
    }

    pub fn element_children_of(&self, id: NodeId) -> Vec<NodeId> {
        self.nodes
            .get(id.0)
            .map(|n| {
                n.children
                    .iter()
                    .copied()
                    .filter(|&c| matches!(self.nodes[c.0].kind, NodeKind::Element(_)))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        let p = self.parent_of(id)?;
        let kids = &self.nodes[p.0].children;
        let idx = kids.iter().position(|&c| c == id)?;
        kids.get(idx + 1).copied()
    }

    pub fn prev_sibling(&self, id: NodeId) -> Option<NodeId> {
        let p = self.parent_of(id)?;
        let kids = &self.nodes[p.0].children;
        let idx = kids.iter().position(|&c| c == id)?;
        idx.checked_sub(1).and_then(|i| kids.get(i).copied())
    }

    pub fn next_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        let p = self.parent_of(id)?;
        let kids = &self.nodes[p.0].children;
        let idx = kids.iter().position(|&c| c == id)?;
        kids[idx + 1..]
            .iter()
            .copied()
            .find(|&n| matches!(self.nodes[n.0].kind, NodeKind::Element(_)))
    }

    pub fn prev_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        let p = self.parent_of(id)?;
        let kids = &self.nodes[p.0].children;
        let idx = kids.iter().position(|&c| c == id)?;
        kids[..idx]
            .iter()
            .rev()
            .copied()
            .find(|&n| matches!(self.nodes[n.0].kind, NodeKind::Element(_)))
    }

    pub fn remove_node(&mut self, node: NodeId) {
        if node == self.root {
            return;
        }
        if let Some((old_parent, prev, next)) = self.detach(node) {
            self.record_style_inval(StyleInval::Tree(old_parent));
            self.mark_style_dirty(old_parent);
            self.mark_layout_dirty(old_parent);
            self.record_mutation(DomMutation::ChildList {
                target: old_parent,
                added: Vec::new(),
                removed: vec![node],
                prev_sibling: prev,
                next_sibling: next,
            });
        }
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
    }

    pub fn clear_children(&mut self, parent: NodeId) {
        let old = std::mem::take(&mut self.nodes[parent.0].children);
        if !old.is_empty() {
            self.mutation_ver = self.mutation_ver.wrapping_add(1);
            for &c in &old {
                self.nodes[c.0].parent = None;
            }
            self.record_style_inval(StyleInval::Tree(parent));
            self.mark_style_dirty(parent);
            self.mark_layout_dirty(parent);
            self.record_mutation(DomMutation::ChildList {
                target: parent,
                added: Vec::new(),
                removed: old,
                prev_sibling: None,
                next_sibling: None,
            });
        }
    }

    fn detach(&mut self, child: NodeId) -> Option<(NodeId, Option<NodeId>, Option<NodeId>)> {
        let old_parent = self.nodes[child.0].parent.take()?;
        let kids = &mut self.nodes[old_parent.0].children;
        let idx = kids.iter().position(|&c| c == child)?;
        let prev = idx.checked_sub(1).and_then(|i| kids.get(i).copied());
        let next = kids.get(idx + 1).copied();
        kids.remove(idx);
        Some((old_parent, prev, next))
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

    fn is_composed_ancestor(&self, cand: NodeId, mut node: NodeId) -> bool {
        let mut steps = 0usize;
        while steps < self.nodes.len() {
            steps += 1;
            let Some(p) = self.parent_or_shadow_host(node) else {
                break;
            };
            if p == cand {
                return true;
            }
            node = p;
        }
        false
    }

    fn find_svg_ref_target(&self, svg_id: NodeId, ref_id: &str) -> Option<NodeId> {
        let mut cur = svg_id;
        let mut hops = 0usize;
        while hops < 32 {
            hops += 1;
            let Some((sr_id, host)) = self.owning_shadow_root(cur) else {
                break;
            };
            if let Some(found) = self
                .iter_elements(sr_id)
                .into_iter()
                .find(|&n| self.elem(n).and_then(ElemData::id) == Some(ref_id))
            {
                return Some(found);
            }
            cur = host;
        }
        if let Some(found) = self.get_element_by_id(ref_id) {
            return Some(found);
        }
        let mut stack = vec![self.root];
        while let Some(nid) = stack.pop() {
            let Some(n) = self.nodes.get(nid.0) else {
                continue;
            };
            if let Some(sr) = n.shadow_root {
                if let Some(found) = self
                    .iter_elements(sr)
                    .into_iter()
                    .find(|&m| self.elem(m).and_then(ElemData::id) == Some(ref_id))
                {
                    return Some(found);
                }
                stack.push(sr);
            }
            for &c in n.children.iter().rev() {
                stack.push(c);
            }
        }
        None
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

    fn mark_svg_dirty(&mut self, id: NodeId) {
        let is_svg_ns = self
            .elem(id)
            .is_some_and(|e| e.ns.as_deref() == Some(html::SVG_NS));
        let mut first_svg: Option<NodeId> = None;
        let mut outer_svg: Option<NodeId> = None;
        let mut cur = Some(id);
        let mut steps = 0usize;
        while let Some(nid) = cur {
            if steps >= self.nodes.len() {
                break;
            }
            steps += 1;
            if self
                .elem(nid)
                .is_some_and(|e| e.tag.eq_ignore_ascii_case("svg"))
            {
                if first_svg.is_none() {
                    first_svg = Some(nid);
                }
                outer_svg = Some(nid);
            }
            cur = self.parent_of(nid);
        }
        if let Some(root) = first_svg {
            self.mark_layout_dirty(root);
            self.mark_paint_dirty(root);
            if let Some(outer) = outer_svg {
                if outer != root {
                    self.mark_layout_dirty(outer);
                    self.mark_paint_dirty(outer);
                }
            }
        } else if is_svg_ns {
            self.mark_layout_dirty(id);
            self.mark_paint_dirty(id);
        }
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        let low = name.to_ascii_lowercase();
        let old_value = {
            let Some(e) = self.elem_mut(id) else {
                return;
            };
            let old = e.get_attr(&low).map(str::to_string);
            e.set_attr(name, value);
            old
        };
        self.sync_elem_atoms(id);
        if low == "class" {
            let old_set: HashSet<&str> = old_value
                .as_deref()
                .map(|s| s.split_whitespace().collect())
                .unwrap_or_default();
            let new_set: HashSet<&str> = value.split_whitespace().collect();
            let mut seen_old = HashSet::new();
            if let Some(old_str) = old_value.as_deref() {
                for c in old_str.split_whitespace() {
                    if !new_set.contains(c) && seen_old.insert(c) {
                        self.record_style_inval(StyleInval::Class(id, c.to_string()));
                    }
                }
            }
            let mut seen_new = HashSet::new();
            for c in value.split_whitespace() {
                if !old_set.contains(c) && seen_new.insert(c) {
                    self.record_style_inval(StyleInval::Class(id, c.to_string()));
                }
            }
        } else if low == "id" {
            if old_value.as_deref() != Some(value) {
                if let Some(old_id) = old_value.as_deref().filter(|s| !s.is_empty()) {
                    self.record_style_inval(StyleInval::Id(id, old_id.to_string()));
                }
                if !value.is_empty() {
                    self.record_style_inval(StyleInval::Id(id, value.to_string()));
                }
            }
        } else if low == "style" {
            self.record_style_inval(StyleInval::SelfOnly(id));
        } else {
            self.record_style_inval(StyleInval::Attr(id, low.clone()));
        }
        self.mark_style_dirty(id);
        self.mark_svg_dirty(id);
        if low == "slot" || low == "name" {
            if let Some(p) = self.parent_of(id) {
                self.mark_layout_dirty(p);
            }
            if let Some(host) = self.shadow_host_of_node(id) {
                self.mark_layout_dirty(host);
            }
        }
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        self.record_mutation(DomMutation::Attributes {
            target: id,
            name: low,
            old_value,
        });
    }

    pub fn remove_attr(&mut self, id: NodeId, name: &str) {
        let low = name.to_ascii_lowercase();
        let mut changed = false;
        let mut old_value = None;
        if let Some(e) = self.elem_mut(id) {
            old_value = e.get_attr(&low).map(str::to_string);
            let before = e.attrs.len();
            e.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case(&low));
            if low == "checked" && e.checked {
                e.checked = false;
                changed = true;
            }
            if low == "value" && (!e.value.is_empty() || e.selected_option.is_some()) {
                e.value.clear();
                e.selected_option = None;
                changed = true;
            }
            if e.attrs.len() != before {
                changed = true;
            }
        }
        if changed {
            self.sync_elem_atoms(id);
            if low == "class" {
                let mut seen = HashSet::new();
                if let Some(old_str) = old_value.as_deref() {
                    for c in old_str.split_whitespace() {
                        if seen.insert(c) {
                            self.record_style_inval(StyleInval::Class(id, c.to_string()));
                        }
                    }
                }
            } else if low == "id" {
                if let Some(old_id) = old_value.as_deref().filter(|s| !s.is_empty()) {
                    self.record_style_inval(StyleInval::Id(id, old_id.to_string()));
                }
            } else if low == "style" {
                self.record_style_inval(StyleInval::SelfOnly(id));
            } else {
                self.record_style_inval(StyleInval::Attr(id, low.clone()));
            }
            self.mark_style_dirty(id);
            self.mark_svg_dirty(id);
            if low == "slot" || low == "name" {
                if let Some(p) = self.parent_of(id) {
                    self.mark_layout_dirty(p);
                }
                if let Some(host) = self.shadow_host_of_node(id) {
                    self.mark_layout_dirty(host);
                }
            }
            self.mutation_ver = self.mutation_ver.wrapping_add(1);
            self.record_mutation(DomMutation::Attributes {
                target: id,
                name: low,
                old_value,
            });
        }
    }

    pub fn has_class(&self, id: NodeId, cls: &str) -> bool {
        self.elem(id).is_some_and(|e| e.has_class(cls))
    }

    pub fn add_class(&mut self, id: NodeId, cls: &str) {
        let old_value = {
            let Some(e) = self.elem_mut(id) else { return };
            if e.has_class(cls) {
                return;
            }
            let old = e.get_attr("class").map(str::to_string);
            let mut cur = old.clone().unwrap_or_default();
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(cls);
            e.set_attr("class", &cur);
            old
        };
        self.sync_elem_atoms(id);
        self.record_style_inval(StyleInval::Class(id, cls.to_string()));
        self.mark_style_dirty(id);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        self.record_mutation(DomMutation::Attributes {
            target: id,
            name: "class".to_string(),
            old_value,
        });
    }

    pub fn remove_class(&mut self, id: NodeId, cls: &str) {
        let old_value = {
            let Some(e) = self.elem_mut(id) else { return };
            let Some(cur) = e.get_attr("class") else { return };
            let old = Some(cur.to_string());
            let next: Vec<&str> = cur.split_whitespace().filter(|c| *c != cls).collect();
            e.set_attr("class", &next.join(" "));
            old
        };
        self.sync_elem_atoms(id);
        self.record_style_inval(StyleInval::Class(id, cls.to_string()));
        self.mark_style_dirty(id);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        self.record_mutation(DomMutation::Attributes {
            target: id,
            name: "class".to_string(),
            old_value,
        });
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
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            let Some(node) = self.nodes.get(cur.0) else { continue };
            match &node.kind {
                NodeKind::Text(t) => out.push_str(t),
                NodeKind::Comment(_) => {}
                _ => {
                    for &c in node.children.iter().rev() {
                        stack.push(c);
                    }
                }
            }
        }
    }

    pub fn set_text_data(&mut self, id: NodeId, data: &str) {
        let (old_value, is_text) = match self.nodes.get_mut(id.0).map(|n| &mut n.kind) {
            Some(NodeKind::Text(s)) => {
                if s == data {
                    return;
                }
                let old = s.clone();
                s.clear();
                s.push_str(data);
                (old, true)
            }
            Some(NodeKind::Comment(s)) => {
                if s == data {
                    return;
                }
                let old = s.clone();
                s.clear();
                s.push_str(data);
                (old, false)
            }
            _ => return,
        };
        self.mark_layout_dirty(id);
        if is_text && old_value.is_empty() != data.is_empty() {
            if let Some(parent) = self.parent_of(id) {
                self.record_style_inval(StyleInval::SelfOnly(parent));
                self.mark_style_dirty(parent);
            }
        }
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        self.record_mutation(DomMutation::CharacterData {
            target: id,
            old_value,
        });
    }

    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        let removed = std::mem::take(&mut self.nodes[id.0].children);
        for &c in &removed {
            self.nodes[c.0].parent = None;
        }
        let mut added = Vec::new();
        if !text.is_empty() {
            let t = self.create_text(text);
            self.nodes[t.0].parent = Some(id);
            self.nodes[id.0].children.push(t);
            added.push(t);
        }
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        if !removed.is_empty() || !added.is_empty() {
            self.record_style_inval(StyleInval::Tree(id));
            if let Some(&t) = added.first() {
                self.mark_style_dirty(t);
                self.mark_layout_dirty(t);
            }
            self.mark_style_dirty(id);
            self.mark_layout_dirty(id);
            self.record_mutation(DomMutation::ChildList {
                target: id,
                added,
                removed,
                prev_sibling: None,
                next_sibling: None,
            });
        }
    }

    pub fn set_inner_html(&mut self, id: NodeId, markup: &str) {
        let removed = std::mem::take(&mut self.nodes[id.0].children);
        for &c in &removed {
            self.nodes[c.0].parent = None;
        }
        let frag = match &self.nodes[id.0].kind {
            NodeKind::Element(e) => {
                html::parse_fragment_with_context(markup, &e.tag, e.ns.as_deref())
            }
            _ => html::parse_fragment(markup),
        };
        let roots = frag.nodes[frag.root.0].children.clone();
        let mut added = Vec::with_capacity(roots.len());
        let prev_logging = self.mutation_logging;
        self.mutation_logging = false;
        for c in roots {
            let cloned = self.import_subtree(&frag, c);
            self.nodes[cloned.0].parent = Some(id);
            self.nodes[id.0].children.push(cloned);
            added.push(cloned);
        }
        self.mutation_logging = prev_logging;
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        if !removed.is_empty() || !added.is_empty() {
            self.record_style_inval(StyleInval::Tree(id));
            if let Some(&first) = added.first() {
                self.mark_style_dirty(first);
                self.mark_layout_dirty(first);
            }
            self.mark_style_dirty(id);
            self.mark_layout_dirty(id);
            self.record_mutation(DomMutation::ChildList {
                target: id,
                added,
                removed,
                prev_sibling: None,
                next_sibling: None,
            });
        }
    }

    fn import_subtree(&mut self, src: &Document, id: NodeId) -> NodeId {
        let new_id = match &src.nodes[id.0].kind {
            NodeKind::Document | NodeKind::Fragment | NodeKind::ShadowRoot { .. } => {
                self.create_element("div", Vec::new())
            }
            NodeKind::Element(e) => {
                let nid = if let Some(ns) = e.ns.as_deref() {
                    let nid = self.create_element_ns(Some(ns), &e.tag);
                    if let Some(dst) = self.elem_mut(nid) {
                        dst.attrs = e.attrs.clone();
                        dst.value = e.value.clone();
                        dst.checked = e.checked;
                    }
                    self.sync_elem_atoms(nid);
                    nid
                } else {
                    let nid = self.create_element(&e.tag, e.attrs.clone());
                    if let Some(dst) = self.elem_mut(nid) {
                        dst.value = e.value.clone();
                        dst.checked = e.checked;
                    }
                    self.sync_elem_atoms(nid);
                    nid
                };
                nid
            }
            NodeKind::Text(t) => self.create_text(t),
            NodeKind::Comment(c) => self.create_comment(c),
        };
        for &c in &src.nodes[id.0].children {
            let child = self.import_subtree(src, c);
            self.nodes[child.0].parent = Some(new_id);
            self.nodes[new_id.0].children.push(child);
            self.nodes[new_id.0].dirty |= DIRTY_CHILD_STYLE | DIRTY_CHILD_LAYOUT;
        }
        if let Some(&src_frag) = src.template_contents.get(&id) {
            let dst_frag = self.template_content_id(new_id);
            for &c in &src.nodes[src_frag.0].children {
                let child = self.import_subtree(src, c);
                self.nodes[child.0].parent = Some(dst_frag);
                self.nodes[dst_frag.0].children.push(child);
                self.nodes[dst_frag.0].dirty |= DIRTY_CHILD_STYLE | DIRTY_CHILD_LAYOUT;
            }
        }
        if let Some((src_sr, open)) = src.shadow_root_of(id) {
            if let Some(dst_sr) = self.attach_shadow(new_id, open) {
                for &c in &src.nodes[src_sr.0].children {
                    let child = self.import_subtree(src, c);
                    self.nodes[child.0].parent = Some(dst_sr);
                    self.nodes[dst_sr.0].children.push(child);
                    self.nodes[dst_sr.0].dirty |= DIRTY_CHILD_STYLE | DIRTY_CHILD_LAYOUT;
                }
            }
        }
        new_id
    }

    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        let container = self.template_contents.get(&id).copied().unwrap_or(id);
        for &c in &self.nodes[container.0].children {
            self.serialize_node(c, &mut out);
        }
        out
    }

    pub fn outer_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_node(id, &mut out);
        out
    }

    #[cfg(test)]
    pub fn serialize_svg_xml(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_svg_node(id, true, None, &mut out);
        out
    }

    #[cfg(test)]
    pub fn serialize_svg_xml_with_color(&self, id: NodeId, current_color_hex: &str) -> String {
        let mut out = String::new();
        let cc = (!current_color_hex.is_empty()).then_some(current_color_hex);
        self.serialize_svg_node(id, true, cc, &mut out);
        out
    }

    pub fn serialize_svg_xml_styled(
        &self,
        id: NodeId,
        styles: &[Rc<crate::web::css::ComputedStyle>],
    ) -> String {
        let root_hex = styles
            .get(id.0)
            .map(|s| s.color.to_hex())
            .unwrap_or_else(|| "#000000".to_string());
        let mut local_ids: HashSet<String> = HashSet::new();
        let mut need_xlink_ns = false;
        let mut use_refs: Vec<(String, String)> = Vec::new();
        let mut scan_stack = vec![id];
        while let Some(nid) = scan_stack.pop() {
            let Some(node) = self.nodes.get(nid.0) else { continue };
            if let NodeKind::Element(e) = &node.kind {
                if !need_xlink_ns
                    && e.attrs.iter().any(|(k, _)| {
                        k.len() >= 6 && k.as_bytes()[..6].eq_ignore_ascii_case(b"xlink:")
                    })
                {
                    need_xlink_ns = true;
                }
                if let Some(el_id) = e.id() {
                    if !el_id.is_empty() {
                        local_ids.insert(el_id.to_string());
                    }
                }
                if e.tag == "use" {
                    need_xlink_ns = true;
                    let href = e.get_attr("href").or_else(|| e.get_attr("xlink:href"));
                    if let Some(ref_id) = href.and_then(|h| h.trim().strip_prefix('#')) {
                        if !ref_id.is_empty() {
                            let use_hex = styles
                                .get(nid.0)
                                .map(|s| s.color.to_hex())
                                .unwrap_or_else(|| root_hex.clone());
                            use_refs.push((ref_id.to_string(), use_hex));
                        }
                    }
                }
            }
            for &c in node.children.iter().rev() {
                scan_stack.push(c);
            }
        }

        let mut external_defs: Vec<(NodeId, String)> = Vec::new();
        let mut seen_refs: HashSet<String> = local_ids;
        let mut ref_queue: VecDeque<(String, String)> = use_refs.into_iter().collect();
        while let Some((ref_id, use_hex)) = ref_queue.pop_front() {
            if external_defs.len() >= 64 || !seen_refs.insert(ref_id.clone()) {
                continue;
            }
            let Some(target) = self.find_svg_ref_target(id, &ref_id) else { continue };
            if target == id || self.is_composed_ancestor(target, id) {
                continue;
            }
            if self.elem(target).is_some_and(|e| matches!(e.tag.as_str(), "script" | "style")) {
                continue;
            }
            external_defs.push((target, use_hex.clone()));
            let mut sub_stack = vec![target];
            while let Some(sub) = sub_stack.pop() {
                let Some(sn) = self.nodes.get(sub.0) else { continue };
                if let NodeKind::Element(se) = &sn.kind {
                    if !need_xlink_ns
                        && se.attrs.iter().any(|(k, _)| {
                            k.len() >= 6 && k.as_bytes()[..6].eq_ignore_ascii_case(b"xlink:")
                        })
                    {
                        need_xlink_ns = true;
                    }
                    if se.tag == "use" {
                        need_xlink_ns = true;
                        let href = se.get_attr("href").or_else(|| se.get_attr("xlink:href"));
                        if let Some(nested) = href.and_then(|h| h.trim().strip_prefix('#')) {
                            if !nested.is_empty() && !seen_refs.contains(nested) {
                                ref_queue.push_back((nested.to_string(), use_hex.clone()));
                            }
                        }
                    }
                }
                for &c in sn.children.iter().rev() {
                    sub_stack.push(c);
                }
            }
        }

        let mut out = String::new();
        self.serialize_svg_node_styled(
            id,
            true,
            false,
            styles,
            &root_hex,
            None,
            need_xlink_ns,
            &external_defs,
            &mut out,
            0,
        );
        out
    }

    fn svg_subtree_has_visible_descendant(
        &self,
        id: NodeId,
        styles: &[Rc<crate::web::css::ComputedStyle>],
        depth: usize,
    ) -> bool {
        if depth >= MAX_DOM_REC_DEPTH {
            return false;
        }
        let Some(node) = self.nodes.get(id.0) else {
            return false;
        };
        for &c in &node.children {
            let Some(cn) = self.nodes.get(c.0) else {
                continue;
            };
            if let NodeKind::Element(ce) = &cn.kind {
                if is_svg_def_tag(&ce.tag) {
                    continue;
                }
                if let Some(cst) = styles.get(c.0) {
                    if cst.display == crate::web::css::Display::None {
                        continue;
                    }
                    if cst.visibility == crate::web::css::Visibility::Visible {
                        return true;
                    }
                }
                if self.svg_subtree_has_visible_descendant(c, styles, depth + 1) {
                    return true;
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn serialize_svg_node_styled(
        &self,
        id: NodeId,
        is_root: bool,
        in_defs: bool,
        styles: &[Rc<crate::web::css::ComputedStyle>],
        root_hex: &str,
        override_color: Option<&str>,
        need_xlink_ns: bool,
        external_defs: &[(NodeId, String)],
        out: &mut String,
        depth: usize,
    ) {
        if depth > MAX_DOM_REC_DEPTH {
            return;
        }
        let Some(node) = self.nodes.get(id.0) else { return };
        match &node.kind {
            NodeKind::Document | NodeKind::Fragment | NodeKind::ShadowRoot { .. } => {
                for &c in &node.children {
                    self.serialize_svg_node_styled(c, false, in_defs, styles, root_hex, override_color, false, &[], out, depth + 1);
                }
            }
            NodeKind::Text(t) => escape_attr(t, out),
            NodeKind::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeKind::Element(e) => {
                if !is_root && !in_defs && !is_svg_def_tag(&e.tag) {
                    if let Some(st) = styles.get(id.0) {
                        if st.display == crate::web::css::Display::None {
                            return;
                        }
                        if st.visibility != crate::web::css::Visibility::Visible
                            && !self.svg_subtree_has_visible_descendant(id, styles, depth)
                        {
                            return;
                        }
                    }
                }
                let wrap_symbol = e.tag == "symbol" && !in_defs;
                if wrap_symbol {
                    out.push_str("<defs>");
                }
                let tag = if e.tag == "symbol" { "svg" } else { svg_tag_name(&e.tag) };
                let (cur_hex, cur_alpha, cur_transparent) = match override_color {
                    Some(hex) => (hex.to_string(), None, false),
                    None => match styles.get(id.0) {
                        Some(s) => {
                            let alpha = if s.color.a > 0 && s.color.a < 255 {
                                Some(s.color.a as f32 / 255.0)
                            } else {
                                None
                            };
                            (s.color.to_hex(), alpha, s.color.a == 0)
                        }
                        None => (root_hex.to_string(), None, false),
                    },
                };
                out.push('<');
                out.push_str(tag);
                let mut emitted_attrs: Vec<&str> = Vec::with_capacity(e.attrs.len() + 6);
                if is_root && tag == "svg" {
                    if e.get_attr("xmlns").is_none() {
                        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
                        emitted_attrs.push("xmlns");
                    }
                    if need_xlink_ns && e.get_attr("xmlns:xlink").is_none() {
                        out.push_str(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
                        emitted_attrs.push("xmlns:xlink");
                    }
                    if e.get_attr("color").is_none() {
                        out.push_str(" color=\"");
                        escape_attr(&cur_hex, out);
                        out.push('"');
                        emitted_attrs.push("color");
                    }
                } else if e.tag == "symbol" {
                    if e.get_attr("width").is_none() {
                        out.push_str(" width=\"100%\"");
                        emitted_attrs.push("width");
                    }
                    if e.get_attr("height").is_none() {
                        out.push_str(" height=\"100%\"");
                        emitted_attrs.push("height");
                    }
                }

                let mut has_fill_attr = false;
                let mut has_stroke_attr = false;
                let mut has_fill_opacity_attr = false;
                let mut has_stroke_opacity_attr = false;
                let mut has_opacity_attr = false;
                let mut has_href = false;
                let mut has_xlink_href = false;
                let mut use_href_val: Option<&str> = None;
                for (k, v) in &e.attrs {
                    if k.eq_ignore_ascii_case("fill") {
                        has_fill_attr = true;
                    } else if k.eq_ignore_ascii_case("stroke") {
                        has_stroke_attr = true;
                    } else if k.eq_ignore_ascii_case("fill-opacity") {
                        has_fill_opacity_attr = true;
                    } else if k.eq_ignore_ascii_case("stroke-opacity") {
                        has_stroke_opacity_attr = true;
                    } else if k.eq_ignore_ascii_case("opacity") {
                        has_opacity_attr = true;
                    } else if k.eq_ignore_ascii_case("href") {
                        has_href = true;
                        use_href_val = Some(v.as_str());
                    } else if k.eq_ignore_ascii_case("xlink:href") {
                        has_xlink_href = true;
                        if use_href_val.is_none() {
                            use_href_val = Some(v.as_str());
                        }
                    }
                }

                let mut attr_fill_alpha: Option<f32> = None;
                let mut attr_stroke_alpha: Option<f32> = None;
                for (k, v) in &e.attrs {
                    let xml_name = svg_attr_name(k);
                    if !is_valid_svg_xml_attr_name(xml_name) || emitted_attrs.contains(&xml_name) {
                        continue;
                    }
                    if k.eq_ignore_ascii_case("style") {
                        let replaced = replace_current_color(v, &cur_hex);
                        let sanitized = rewrite_svg_style_attr(&replaced, is_root && tag == "svg");
                        if sanitized.trim().is_empty() {
                            continue;
                        }
                        emitted_attrs.push(xml_name);
                        out.push(' ');
                        out.push_str(xml_name);
                        out.push_str("=\"");
                        escape_attr(&sanitized, out);
                        out.push('"');
                        continue;
                    }
                    emitted_attrs.push(xml_name);
                    out.push(' ');
                    out.push_str(xml_name);
                    out.push_str("=\"");
                    if k.eq_ignore_ascii_case("fill") {
                        let is_cc = v.trim().eq_ignore_ascii_case("currentcolor");
                        if is_cc && cur_transparent {
                            out.push_str("none");
                        } else {
                            let replaced = replace_current_color(v, &cur_hex);
                            let (paint, alpha) = crate::web::css::split_svg_paint(&replaced);
                            if alpha.is_some() {
                                attr_fill_alpha = alpha;
                            } else if is_cc {
                                attr_fill_alpha = cur_alpha;
                            }
                            escape_attr(&paint, out);
                        }
                    } else if k.eq_ignore_ascii_case("stroke") {
                        let is_cc = v.trim().eq_ignore_ascii_case("currentcolor");
                        if is_cc && cur_transparent {
                            out.push_str("none");
                        } else {
                            let replaced = replace_current_color(v, &cur_hex);
                            let (paint, alpha) = crate::web::css::split_svg_paint(&replaced);
                            if alpha.is_some() {
                                attr_stroke_alpha = alpha;
                            } else if is_cc {
                                attr_stroke_alpha = cur_alpha;
                            }
                            escape_attr(&paint, out);
                        }
                    } else if is_root && tag == "svg" && k.eq_ignore_ascii_case("color") {
                        let replaced = replace_current_color(v, &cur_hex);
                        let (paint, _) = crate::web::css::split_svg_paint(&replaced);
                        escape_attr(&paint, out);
                    } else {
                        escape_attr(v, out);
                    }
                    out.push('"');
                }
                if let Some(a) = attr_fill_alpha {
                    if !has_fill_opacity_attr && !emitted_attrs.contains(&"fill-opacity") {
                        emitted_attrs.push("fill-opacity");
                        let _ = std::fmt::Write::write_fmt(
                            out,
                            format_args!(" fill-opacity=\"{a:.3}\""),
                        );
                    }
                }
                if let Some(a) = attr_stroke_alpha {
                    if !has_stroke_opacity_attr && !emitted_attrs.contains(&"stroke-opacity") {
                        emitted_attrs.push("stroke-opacity");
                        let _ = std::fmt::Write::write_fmt(
                            out,
                            format_args!(" stroke-opacity=\"{a:.3}\""),
                        );
                    }
                }

                if e.tag == "use" {
                    if let Some(hv) = use_href_val {
                        if !has_xlink_href && !emitted_attrs.contains(&"xlink:href") {
                            emitted_attrs.push("xlink:href");
                            out.push_str(" xlink:href=\"");
                            escape_attr(hv, out);
                            out.push('"');
                        }
                        if !has_href && !emitted_attrs.contains(&"href") {
                            emitted_attrs.push("href");
                            out.push_str(" href=\"");
                            escape_attr(hv, out);
                            out.push('"');
                        }
                    }
                }

                let is_paintable = e.tag.eq_ignore_ascii_case("svg")
                    || e.tag.eq_ignore_ascii_case("path")
                    || e.tag.eq_ignore_ascii_case("circle")
                    || e.tag.eq_ignore_ascii_case("rect")
                    || e.tag.eq_ignore_ascii_case("polygon")
                    || e.tag.eq_ignore_ascii_case("polyline")
                    || e.tag.eq_ignore_ascii_case("line")
                    || e.tag.eq_ignore_ascii_case("ellipse")
                    || e.tag.eq_ignore_ascii_case("g")
                    || e.tag.eq_ignore_ascii_case("text")
                    || e.tag.eq_ignore_ascii_case("use");
                if is_paintable && override_color.is_none() {
                    if let Some(st) = styles.get(id.0) {
                        if !has_fill_attr && !emitted_attrs.contains(&"fill") {
                            if let Some(css_fill) = st.svg_fill() {
                                let is_cc = css_fill.trim().eq_ignore_ascii_case("currentcolor");
                                let resolved = replace_current_color(css_fill, &cur_hex);
                                let (paint, alpha) = crate::web::css::split_svg_paint(&resolved);
                                let eff_alpha = alpha.or(if is_cc { cur_alpha } else { None });
                                emitted_attrs.push("fill");
                                out.push_str(" fill=\"");
                                if is_cc && cur_transparent {
                                    out.push_str("none");
                                } else {
                                    escape_attr(&paint, out);
                                }
                                out.push('"');
                                if let Some(a) = eff_alpha {
                                    if !has_fill_opacity_attr && !emitted_attrs.contains(&"fill-opacity") {
                                        emitted_attrs.push("fill-opacity");
                                        let _ = std::fmt::Write::write_fmt(
                                            out,
                                            format_args!(" fill-opacity=\"{a:.3}\""),
                                        );
                                    }
                                }
                            }
                        }
                        if !has_stroke_attr && !emitted_attrs.contains(&"stroke") {
                            if let Some(css_stroke) = st.svg_stroke() {
                                let is_cc = css_stroke.trim().eq_ignore_ascii_case("currentcolor");
                                let resolved = replace_current_color(css_stroke, &cur_hex);
                                let (paint, alpha) = crate::web::css::split_svg_paint(&resolved);
                                let eff_alpha = alpha.or(if is_cc { cur_alpha } else { None });
                                emitted_attrs.push("stroke");
                                out.push_str(" stroke=\"");
                                if is_cc && cur_transparent {
                                    out.push_str("none");
                                } else {
                                    escape_attr(&paint, out);
                                }
                                out.push('"');
                                if let Some(a) = eff_alpha {
                                    if !has_stroke_opacity_attr && !emitted_attrs.contains(&"stroke-opacity") {
                                        emitted_attrs.push("stroke-opacity");
                                        let _ = std::fmt::Write::write_fmt(
                                            out,
                                            format_args!(" stroke-opacity=\"{a:.3}\""),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                if !is_root && !has_opacity_attr && !is_svg_def_tag(&e.tag) && !emitted_attrs.contains(&"opacity") {
                    if let Some(st) = styles.get(id.0) {
                        if st.opacity.is_finite() && st.opacity < 0.999 {
                            let op = st.opacity.clamp(0.0, 1.0);
                            let _ = std::fmt::Write::write_fmt(
                                out,
                                format_args!(" opacity=\"{op:.3}\""),
                            );
                        }
                    }
                }

                let emit_defs = is_root && tag == "svg" && !external_defs.is_empty();
                if node.children.is_empty() && !emit_defs {
                    out.push_str("/>");
                } else {
                    out.push('>');
                    if emit_defs {
                        out.push_str("<defs>");
                        for (target_id, use_hex) in external_defs {
                            self.serialize_svg_node_styled(
                                *target_id,
                                false,
                                true,
                                styles,
                                root_hex,
                                Some(use_hex.as_str()),
                                false,
                                &[],
                                out,
                                depth + 1,
                            );
                        }
                        out.push_str("</defs>");
                    }
                    let child_in_defs = in_defs || e.tag == "defs" || wrap_symbol;
                    for &c in &node.children {
                        self.serialize_svg_node_styled(
                            c,
                            false,
                            child_in_defs,
                            styles,
                            root_hex,
                            override_color,
                            false,
                            &[],
                            out,
                            depth + 1,
                        );
                    }
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
                if wrap_symbol {
                    out.push_str("</defs>");
                }
            }
        }
    }

    #[cfg(test)]
    fn serialize_svg_node(&self, id: NodeId, is_root: bool, current_color: Option<&str>, out: &mut String) {
        let Some(node) = self.nodes.get(id.0) else { return };
        match &node.kind {
            NodeKind::Document | NodeKind::Fragment | NodeKind::ShadowRoot { .. } => {
                for &c in &node.children {
                    self.serialize_svg_node(c, false, current_color, out);
                }
            }
            NodeKind::Text(t) => escape_attr(t, out),
            NodeKind::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeKind::Element(e) => {
                let tag = svg_tag_name(&e.tag);
                out.push('<');
                out.push_str(tag);
                if is_root && tag == "svg" {
                    if e.get_attr("xmlns").is_none() {
                        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
                    }
                    if let Some(hex) = current_color {
                        if e.get_attr("color").is_none() {
                            out.push_str(" color=\"");
                            escape_attr(hex, out);
                            out.push('"');
                        }
                    }
                }
                for (k, v) in &e.attrs {
                    out.push(' ');
                    out.push_str(svg_attr_name(k));
                    out.push_str("=\"");
                    if let Some(hex) = current_color {
                        if k.eq_ignore_ascii_case("fill")
                            || k.eq_ignore_ascii_case("stroke")
                            || (is_root && tag == "svg" && k.eq_ignore_ascii_case("color"))
                        {
                            let replaced = replace_current_color(v, hex);
                            escape_attr(&replaced, out);
                        } else {
                            escape_attr(v, out);
                        }
                    } else {
                        escape_attr(v, out);
                    }
                    out.push('"');
                }
                if node.children.is_empty() {
                    out.push_str("/>");
                } else {
                    out.push('>');
                    for &c in &node.children {
                        self.serialize_svg_node(c, false, current_color, out);
                    }
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
            }
        }
    }

    fn serialize_node(&self, id: NodeId, out: &mut String) {
        self.serialize_node_inner(id, 0, out);
    }

    fn serialize_node_inner(&self, id: NodeId, depth: usize, out: &mut String) {
        if depth >= MAX_DOM_REC_DEPTH {
            return;
        }
        match &self.nodes[id.0].kind {
            NodeKind::Document | NodeKind::Fragment | NodeKind::ShadowRoot { .. } => {
                for &c in &self.nodes[id.0].children {
                    self.serialize_node_inner(c, depth + 1, out);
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
                    let container = self.template_contents.get(&id).copied().unwrap_or(id);
                    for &c in &self.nodes[container.0].children {
                        if raw {
                            if let NodeKind::Text(t) = &self.nodes[c.0].kind {
                                out.push_str(t);
                                continue;
                            }
                        }
                        self.serialize_node_inner(c, depth + 1, out);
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
            let is_inert = match &self.nodes[id.0].kind {
                NodeKind::Element(e) => {
                    out.push(id);
                    matches!(e.tag.as_str(), "template" | "noscript")
                }
                _ => false,
            };
            if !is_inert {
                for &c in self.nodes[id.0].children.iter().rev() {
                    stack.push(c);
                }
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

    pub fn base_href(&self) -> Option<String> {
        for id in self.iter_elements(self.root) {
            if let Some(e) = self.elem(id) {
                if e.tag == "base" {
                    if let Some(href) = e.get_attr("href").map(str::trim).filter(|s| !s.is_empty()) {
                        return Some(href.to_string());
                    }
                }
            }
        }
        None
    }

    pub fn effective_img_src_with_density(&self, img_id: NodeId, dpr: f32) -> Option<(String, f32)> {
        let e = self.elem(img_id)?;
        let mut unsupported_fallback: Option<(String, f32)> = None;
        if let Some(pid) = self.parent_of(img_id) {
            if self.elem(pid).is_some_and(|pe| pe.tag == "picture") {
                for cid in self.element_children_of(pid) {
                    if cid == img_id {
                        break;
                    }
                    let Some(ce) = self.elem(cid) else { continue };
                    if ce.tag != "source" {
                        continue;
                    }
                    let (is_img, supported) = is_supported_img_mime(ce.get_attr("type").unwrap_or(""));
                    if !is_img {
                        continue;
                    }
                    let cand = ce
                        .get_attr("srcset")
                        .and_then(|s| pick_srcset_candidate(s, dpr))
                        .or_else(|| {
                            ce.get_attr("src")
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|s| (s.to_string(), 1.0))
                        });
                    if let Some(pair) = cand {
                        if supported {
                            return Some(pair);
                        }
                        if unsupported_fallback.is_none() {
                            unsupported_fallback = Some(pair);
                        }
                    }
                }
            }
        }
        if let Some(pair) = e.get_attr("srcset").and_then(|s| pick_srcset_candidate(s, dpr)) {
            return Some(pair);
        }
        if let Some(src) = e.get_attr("src").map(str::trim).filter(|s| !s.is_empty()) {
            return Some((src.to_string(), 1.0));
        }
        unsupported_fallback
    }

    pub fn effective_img_src(&self, img_id: NodeId, dpr: f32) -> Option<String> {
        self.effective_img_src_with_density(img_id, dpr).map(|(s, _)| s)
    }

    pub fn meta_refresh_ms(&self) -> Option<(u64, Option<String>)> {
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "meta" {
                continue;
            }
            if !e
                .get_attr("http-equiv")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh"))
            {
                continue;
            }
            let Some(content) = e.get_attr("content").map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let (delay_raw, rest_opt) = match content.split_once([';', ',']) {
                Some((d, r)) => (d.trim(), Some(r.trim())),
                None => (content, None),
            };
            let Ok(delay_sec) = delay_raw.parse::<f64>() else {
                continue;
            };
            if !delay_sec.is_finite() || delay_sec < 0.0 {
                continue;
            }
            let delay_ms = (delay_sec * 1000.0).round().clamp(0.0, 86_400_000.0) as u64;
            let target_url = rest_opt.and_then(|rest| {
                if rest.is_empty() {
                    return None;
                }
                let after = if rest.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("url")) {
                    let tail = rest[3..].trim_start();
                    if let Some(rhs) = tail.strip_prefix('=') {
                        rhs.trim()
                    } else {
                        rest
                    }
                } else {
                    rest
                };
                let unquoted = if (after.starts_with('"') && after.ends_with('"') && after.len() >= 2)
                    || (after.starts_with('\'') && after.ends_with('\'') && after.len() >= 2)
                {
                    &after[1..after.len() - 1]
                } else {
                    after
                };
                let cleaned = unquoted.trim();
                (!cleaned.is_empty()).then(|| cleaned.to_string())
            });
            return Some((delay_ms, target_url));
        }
        None
    }

    #[cfg(test)]
    pub fn meta_refresh(&self) -> Option<(u64, Option<String>)> {
        self.meta_refresh_ms().map(|(ms, url)| (ms.div_ceil(1000), url))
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
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
    }

    pub fn favicon_urls(&self, base: &ParsedUrl) -> Vec<String> {
        let mut out = Vec::new();
        let mut svgs = Vec::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "link" {
                continue;
            }
            let rel = e.get_attr("rel").unwrap_or("").to_ascii_lowercase();
            if rel.split_whitespace().any(|r| r == "icon") || rel.starts_with("apple-touch-icon") {
                if let Some(href) = e.get_attr("href").filter(|h| !h.is_empty()) {
                    if let Some(u) = base.resolve(href) {
                        let path_part = href.to_ascii_lowercase();
                        let path_no_q = path_part.split(['?', '#']).next().unwrap_or("");
                        let is_svg = path_no_q.ends_with(".svg")
                            || e.get_attr("type").is_some_and(|t| t.to_ascii_lowercase().contains("svg"));
                        if is_svg {
                            svgs.push(u.raw);
                        } else {
                            out.push(u.raw);
                        }
                    }
                }
            }
        }
        out.extend(svgs);
        out
    }

    pub fn stylesheet_urls(&self, base: &ParsedUrl) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "link" || e.get_attr("disabled").is_some() {
                continue;
            }
            let rel = e.get_attr("rel").unwrap_or("").to_ascii_lowercase();
            let mut has_stylesheet = false;
            let mut has_alternate = false;
            for tok in rel.split_whitespace() {
                if tok == "stylesheet" {
                    has_stylesheet = true;
                } else if tok == "alternate" {
                    has_alternate = true;
                }
            }
            if !has_stylesheet || has_alternate {
                continue;
            }
            if let Some(media) = e.get_attr("media") {
                if !stylesheet_media_applicable(media) {
                    continue;
                }
            }
            if let Some(href) = e.get_attr("href").filter(|h| !h.is_empty()) {
                if let Some(u) = base.resolve(href) {
                    if seen.insert(u.raw.clone()) {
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

    pub fn shadow_styles(&self, sr: NodeId) -> Vec<String> {
        let mut out = Vec::new();
        if !matches!(
            self.nodes.get(sr.0).map(|n| &n.kind),
            Some(NodeKind::ShadowRoot { .. })
        ) {
            return out;
        }
        for id in self.iter_elements(sr) {
            if self.elem(id).is_some_and(|e| e.tag == "style") {
                let css = self.text_content(id);
                if !css.trim().is_empty() {
                    out.push(css);
                }
            }
        }
        if let Some(adopted) = self.shadow_adopted_sheets.get(&sr) {
            for sheet in adopted {
                let css = sheet.read().unwrap_or_else(|e| e.into_inner());
                if !css.trim().is_empty() {
                    out.push(css.clone());
                }
            }
        }
        out
    }

    pub fn scripts(&self, base: &ParsedUrl) -> Vec<ScriptTag> {
        let mut out = Vec::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "script" {
                continue;
            }
            let kind = e.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
            let is_module = kind == "module";
            if !kind.is_empty()
                && !is_module
                && !matches!(kind.as_str(), "text/javascript" | "application/javascript")
            {
                continue;
            }
            let is_defer = e.get_attr("defer").is_some();
            let is_async = e.get_attr("async").is_some();
            if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
                if let Some(u) = base.resolve(src) {
                    out.push(ScriptTag {
                        src: Some(u.raw),
                        code: String::new(),
                        is_module,
                        is_defer,
                        is_async,
                    });
                }
            } else {
                let code = self.text_content(id);
                if !code.trim().is_empty() {
                    out.push(ScriptTag {
                        src: None,
                        code,
                        is_module,
                        is_defer,
                        is_async,
                    });
                }
            }
        }
        out
    }

    pub fn get_elements_by_tag_name(&self, scope: NodeId, tag: &str) -> Vec<NodeId> {
        let want_all = tag == "*";
        let low = tag.to_ascii_lowercase();
        self.iter_elements(scope)
            .into_iter()
            .filter(|&id| {
                !(id == scope && matches!(self.nodes[scope.0].kind, NodeKind::Element(_)))
                    && self
                        .elem(id)
                        .is_some_and(|e| want_all || e.tag.eq_ignore_ascii_case(&low))
            })
            .collect()
    }

    pub fn get_elements_by_class_name(&self, scope: NodeId, names: &str) -> Vec<NodeId> {
        let need: Vec<&str> = names.split_whitespace().collect();
        if need.is_empty() {
            return Vec::new();
        }
        self.iter_elements(scope)
            .into_iter()
            .filter(|&id| {
                !(id == scope && matches!(self.nodes[scope.0].kind, NodeKind::Element(_)))
                    && need.iter().all(|cls| self.has_class(id, cls))
            })
            .collect()
    }

    #[cfg(test)]
    pub fn extract_media_dom_json(&self, base: &ParsedUrl, ua: &str) -> Option<String> {
        self.extract_media_dom_json_with_states(base, ua, None)
    }

    pub fn extract_media_dom_json_with_states(
        &self,
        base: &ParsedUrl,
        ua: &str,
        media_states: Option<&HashMap<NodeId, (f64, bool, u32, u32)>>,
    ) -> Option<String> {
        let mut items = Vec::new();
        for id in self.iter_elements(self.root) {
            if items.len() >= 20 {
                break;
            }
            let Some(e) = self.elem(id) else { continue };
            if e.tag != "video" && e.tag != "audio" {
                continue;
            }
            let default_kind = if e.tag == "audio" { "audio" } else { "video" };
            let attr_w = e.get_attr("width").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            let attr_h = e.get_attr("height").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            let live_state = media_states.and_then(|m| m.get(&id).copied());
            let (d, p, w, h) = match live_state {
                Some((dur, playing, vw, vh)) => (
                    if dur.is_finite() && dur > 0.0 { dur } else { 0.0 },
                    playing,
                    if vw > 0 { vw } else { attr_w },
                    if vh > 0 { vh } else { attr_h },
                ),
                None => (0.0, false, attr_w, attr_h),
            };
            let has_meta = live_state.is_some() || h > 0 || d > 0.0 || p;
            let caption = self.media_caption(id);
            let mut candidates = Vec::new();
            if let Some(src) = e.get_attr("src").filter(|s| !s.is_empty()) {
                candidates.push((src.to_string(), e.get_attr("type").unwrap_or("").to_string()));
            }
            for child in self.iter_elements(id) {
                if let Some(ce) = self.elem(child).filter(|x| x.tag == "source") {
                    if let Some(src) = ce.get_attr("src").filter(|s| !s.is_empty()) {
                        candidates.push((src.to_string(), ce.get_attr("type").unwrap_or("").to_string()));
                    }
                }
            }
            if candidates.is_empty() && has_meta {
                candidates.push((String::new(), e.get_attr("type").unwrap_or("").to_string()));
            }
            for (raw_src, mime) in candidates {
                if items.len() >= 20 {
                    break;
                }
                let low_raw = raw_src.to_ascii_lowercase();
                let (src_out, kind) = if raw_src.is_empty() || low_raw.starts_with("blob:") {
                    if !has_meta {
                        continue;
                    }
                    (raw_src, default_kind)
                } else {
                    let Some(resolved) = base.resolve(&raw_src) else { continue };
                    let is_http = resolved.scheme == "http" || resolved.scheme == "https";
                    if !is_http {
                        if !has_meta {
                            continue;
                        }
                        (resolved.raw, default_kind)
                    } else {
                        let low_url = resolved.raw.to_ascii_lowercase();
                        let low_mime = mime.to_ascii_lowercase();
                        let k = if low_url.contains(".m3u8") || low_mime.contains("mpegurl") {
                            "hls"
                        } else if default_kind == "audio" || low_mime.starts_with("audio/") {
                            "audio"
                        } else {
                            "video"
                        };
                        (resolved.raw, k)
                    }
                };
                let d_json = if d > 0.0 {
                    serde_json::json!(d)
                } else {
                    serde_json::json!(0)
                };
                items.push(serde_json::json!({
                    "src": src_out,
                    "kind": kind,
                    "w": w,
                    "h": h,
                    "d": d_json,
                    "p": p,
                    "t": caption,
                }));
            }
        }
        if items.is_empty() {
            return None;
        }
        let payload = serde_json::json!({
            "__madify_media": true,
            "title": self.title(),
            "ua": ua,
            "items": items,
        });
        serde_json::to_string(&payload).ok()
    }

    fn media_caption(&self, id: NodeId) -> String {
        if let Some(e) = self.elem(id) {
            for attr in ["aria-label", "title", "data-title"] {
                if let Some(v) = e.get_attr(attr).map(str::trim).filter(|s| !s.is_empty()) {
                    return v.to_string();
                }
            }
        }
        let mut cur = self.parent_of(id);
        for _ in 0..8 {
            let Some(p) = cur else { break };
            if let Some(pe) = self.elem(p) {
                let is_tiktok_container = matches!(
                    pe.get_attr("data-e2e"),
                    Some("recommend-list-item-container" | "explore-item")
                );
                if is_tiktok_container || matches!(pe.tag.as_str(), "figure" | "article" | "section") {
                    let children = self.iter_elements(p);
                    if is_tiktok_container {
                        for ch in &children {
                            if let Some(ce) = self.elem(*ch) {
                                if matches!(
                                    ce.get_attr("data-e2e"),
                                    Some("video-desc" | "browse-video-desc" | "explore-card-desc")
                                ) {
                                    let txt = self.text_content(*ch).split_whitespace().collect::<Vec<_>>().join(" ");
                                    if !txt.is_empty() {
                                        return txt;
                                    }
                                }
                            }
                        }
                    }
                    for ch in children {
                        if let Some(ce) = self.elem(ch) {
                            let is_desc = matches!(
                                ce.get_attr("data-e2e"),
                                Some("video-desc" | "browse-video-desc" | "explore-card-desc")
                            );
                            if is_desc || matches!(ce.tag.as_str(), "figcaption" | "h1" | "h2" | "h3" | "h4") {
                                let txt = self.text_content(ch).split_whitespace().collect::<Vec<_>>().join(" ");
                                if !txt.is_empty() {
                                    return txt;
                                }
                            }
                        }
                    }
                }
            }
            cur = self.parent_of(p);
        }
        String::new()
    }

    pub fn get_element_by_id(&self, id_str: &str) -> Option<NodeId> {
        self.iter_elements(self.root)
            .into_iter()
            .find(|&n| self.elem(n).and_then(ElemData::id) == Some(id_str))
    }

    pub fn find_anchor(&self, fragment: &str) -> Option<NodeId> {
        let frag = fragment.strip_prefix('#').unwrap_or(fragment);
        if frag.is_empty() {
            return None;
        }
        let find = |needle: &str| {
            self.get_element_by_id(needle).or_else(|| {
                self.iter_elements(self.root).into_iter().find(|&id| {
                    self.elem(id)
                        .is_some_and(|e| e.tag == "a" && e.get_attr("name") == Some(needle))
                })
            })
        };
        find(frag).or_else(|| {
            let decoded = crate::web::url::percent_decode(frag);
            if decoded != frag && !decoded.is_empty() {
                find(&decoded)
            } else {
                None
            }
        })
    }

    pub fn query_selector(&self, scope: NodeId, selector: &str) -> Option<NodeId> {
        self.query_selector_all(scope, selector).into_iter().next()
    }

    pub fn query_selector_all(&self, scope: NodeId, selector: &str) -> Vec<NodeId> {
        let groups: Vec<Vec<(Option<char>, SimpleCompound)>> = split_selector_list(selector)
            .into_iter()
            .filter_map(|g| parse_selector_chain(g.trim()))
            .collect();
        if groups.is_empty() {
            return Vec::new();
        }
        let state = MatchState::default();
        let mut out = Vec::new();
        for id in self.iter_elements(scope) {
            if id == scope && matches!(self.nodes[scope.0].kind, NodeKind::Element(_)) {
                continue;
            }
            if groups
                .iter()
                .any(|chain| self.matches_chain_with_scope(id, chain, &state, Some(scope), 0))
            {
                out.push(id);
            }
        }
        out
    }

    pub fn matches_selector(&self, id: NodeId, selector: &str) -> bool {
        self.matches_selector_with_state(id, selector, None, None, None)
    }

    pub fn matches_selector_with_state(
        &self,
        id: NodeId,
        selector: &str,
        hovered: Option<NodeId>,
        focused: Option<NodeId>,
        active: Option<NodeId>,
    ) -> bool {
        let state = MatchState {
            hovered,
            focused,
            active,
        };
        self.matches_selector_with_state_depth(id, selector, &state, 0)
    }

    #[allow(dead_code)]
    pub fn matches_compiled(&self, id: NodeId, compiled: &CompiledSelector, state: &MatchState) -> bool {
        self.matches_compiled_depth(id, compiled, state, 0)
    }

    #[allow(dead_code)]
    pub fn matches_compiled_with_bloom(
        &self,
        id: NodeId,
        sel: &CompiledSelector,
        state: &MatchState,
        anc_bloom: u64,
    ) -> bool {
        if (sel.ancestor_bloom & anc_bloom) != sel.ancestor_bloom {
            return false;
        }
        self.matches_compiled(id, sel, state)
    }

    #[allow(dead_code)]
    pub fn matches_compiled_depth(
        &self,
        id: NodeId,
        compiled: &CompiledSelector,
        state: &MatchState,
        depth: usize,
    ) -> bool {
        if compiled.parts.is_empty() || depth >= MAX_SEL_DEPTH {
            return false;
        }
        self.matches_chain_at(id, &compiled.parts, compiled.parts.len(), state, None, depth)
    }

    fn matches_selector_with_state_depth(
        &self,
        id: NodeId,
        selector: &str,
        state: &MatchState,
        depth: usize,
    ) -> bool {
        if depth >= MAX_SEL_DEPTH {
            return false;
        }
        split_selector_list(selector).into_iter().any(|g| {
            parse_selector_chain(g.trim())
                .is_some_and(|chain| self.matches_chain_with_scope(id, &chain, state, None, depth))
        })
    }

    fn matches_chain_with_scope(
        &self,
        id: NodeId,
        chain: &[(Option<char>, SimpleCompound)],
        state: &MatchState,
        scope: Option<NodeId>,
        depth: usize,
    ) -> bool {
        self.matches_chain_at(id, chain, chain.len(), state, scope, depth)
    }

    fn matches_chain_at(
        &self,
        id: NodeId,
        chain: &[(Option<char>, SimpleCompound)],
        len: usize,
        state: &MatchState,
        scope: Option<NodeId>,
        depth: usize,
    ) -> bool {
        if len == 0 || depth >= MAX_SEL_DEPTH {
            return false;
        }
        let (comb, comp) = &chain[len - 1];
        if !self.matches_compound_base(id, comp, state, scope, depth) {
            return false;
        }
        let chain_ok = if len == 1 {
            true
        } else {
            let next_depth = depth + 1;
            let prev_is_host = chain[len - 2].1.pseudos.iter().any(|p| {
                let name = p.split('(').next().unwrap_or(p);
                name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("host-context")
            });
            match comb.unwrap_or(' ') {
                '>' => self.nodes[id.0].parent.is_some_and(|p| {
                    let target = match self.nodes[p.0].kind {
                        NodeKind::ShadowRoot { host, .. } if prev_is_host => host,
                        _ => p,
                    };
                    self.matches_chain_at(target, chain, len - 1, state, scope, next_depth)
                }),
                '+' => self.prev_element_sibling(id).is_some_and(|prev| {
                    self.matches_chain_at(prev, chain, len - 1, state, scope, next_depth)
                }),
                '~' => self.prev_element_siblings_any(id, |prev| {
                    self.matches_chain_at(prev, chain, len - 1, state, scope, next_depth)
                }),
                _ => {
                    let mut cur = self.nodes[id.0].parent;
                    let mut found = false;
                    while let Some(anc) = cur {
                        if let NodeKind::ShadowRoot { host, .. } = self.nodes[anc.0].kind {
                            if prev_is_host
                                && self.matches_chain_at(
                                    host,
                                    chain,
                                    len - 1,
                                    state,
                                    scope,
                                    next_depth,
                                )
                            {
                                found = true;
                            }
                            break;
                        }
                        if self.matches_chain_at(anc, chain, len - 1, state, scope, next_depth) {
                            found = true;
                            break;
                        }
                        cur = self.nodes[anc.0].parent;
                    }
                    found
                }
            }
        };
        chain_ok && self.matches_compound_has(id, comp, state, scope, depth)
    }

    fn prev_element_siblings_any(&self, id: NodeId, mut f: impl FnMut(NodeId) -> bool) -> bool {
        let Some(p) = self.parent_of(id) else {
            return false;
        };
        let kids = &self.nodes[p.0].children;
        let Some(idx) = kids.iter().position(|&c| c == id) else {
            return false;
        };
        for &sib in kids[..idx].iter().rev() {
            if matches!(self.nodes[sib.0].kind, NodeKind::Element(_)) && f(sib) {
                return true;
            }
        }
        false
    }

    fn any_descendant_elem(&self, root: NodeId, mut f: impl FnMut(NodeId) -> bool) -> bool {
        if self
            .elem(root)
            .is_some_and(|e| matches!(e.tag.as_str(), "template" | "noscript"))
        {
            return false;
        }
        let mut stack: Vec<NodeId> = Vec::new();
        for &c in self.nodes[root.0].children.iter().rev() {
            stack.push(c);
        }
        while let Some(nid) = stack.pop() {
            let is_inert = match &self.nodes[nid.0].kind {
                NodeKind::Element(e) => {
                    if f(nid) {
                        return true;
                    }
                    matches!(e.tag.as_str(), "template" | "noscript")
                }
                _ => false,
            };
            if !is_inert {
                for &c in self.nodes[nid.0].children.iter().rev() {
                    stack.push(c);
                }
            }
        }
        false
    }

    fn matches_compound_base(
        &self,
        id: NodeId,
        comp: &SimpleCompound,
        state: &MatchState,
        scope: Option<NodeId>,
        depth: usize,
    ) -> bool {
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
        for (attr, op, val, ci) in &comp.attrs {
            let Some(actual) = e.get_attr(attr) else { return false };
            if let (Some(op), Some(want)) = (op.as_deref(), val.as_deref()) {
                let ci = *ci;
                let ok = match op {
                    "=" => {
                        if ci { actual.eq_ignore_ascii_case(want) } else { actual == want }
                    }
                    "^=" => {
                        if ci {
                            actual.to_ascii_lowercase().starts_with(&want.to_ascii_lowercase())
                        } else {
                            actual.starts_with(want)
                        }
                    }
                    "$=" => {
                        if ci {
                            actual.to_ascii_lowercase().ends_with(&want.to_ascii_lowercase())
                        } else {
                            actual.ends_with(want)
                        }
                    }
                    "*=" => {
                        if ci {
                            actual.to_ascii_lowercase().contains(&want.to_ascii_lowercase())
                        } else {
                            actual.contains(want)
                        }
                    }
                    "~=" => actual.split_whitespace().any(|w| {
                        if ci { w.eq_ignore_ascii_case(want) } else { w == want }
                    }),
                    "|=" => {
                        let eq = |a: &str, b: &str| {
                            if ci { a.eq_ignore_ascii_case(b) } else { a == b }
                        };
                        eq(actual, want)
                            || actual
                                .split_once('-')
                                .is_some_and(|(prefix, _)| eq(prefix, want))
                    }
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
        }
        for pseudo in &comp.pseudos {
            if is_has_pseudo(pseudo) {
                continue;
            }
            if !self.matches_pseudo(id, pseudo, state, scope, depth) {
                return false;
            }
        }
        true
    }

    fn matches_compound_has(
        &self,
        id: NodeId,
        comp: &SimpleCompound,
        state: &MatchState,
        scope: Option<NodeId>,
        depth: usize,
    ) -> bool {
        for pseudo in &comp.pseudos {
            if is_has_pseudo(pseudo) && !self.matches_pseudo(id, pseudo, state, scope, depth) {
                return false;
            }
        }
        true
    }

    fn has_sibling_of_same_tag(&self, id: NodeId, tag: &str, forward: bool) -> bool {
        let Some(p) = self.parent_of(id) else {
            return false;
        };
        let kids = &self.nodes[p.0].children;
        let Some(idx) = kids.iter().position(|&c| c == id) else {
            return false;
        };
        let slice = if forward { &kids[idx + 1..] } else { &kids[..idx] };
        slice
            .iter()
            .any(|&sib| self.elem(sib).is_some_and(|se| se.tag.eq_ignore_ascii_case(tag)))
    }

    fn matches_nth_child(
        &self,
        id: NodeId,
        expr: &str,
        from_end: bool,
        state: &MatchState,
        scope: Option<NodeId>,
        depth: usize,
    ) -> bool {
        let Some(parent) = self.parent_of(id) else {
            return false;
        };
        let (anb, of_sel) = split_nth_of(expr);
        let filter_chains = if let Some(sel_str) = of_sel {
            if depth + 1 >= MAX_SEL_DEPTH {
                return false;
            }
            let sel_trimmed = sel_str.trim();
            if sel_trimmed.is_empty() {
                return false;
            }
            let chains: Vec<Vec<(Option<char>, SimpleCompound)>> = split_selector_list(sel_trimmed)
                .into_iter()
                .filter_map(|s| parse_selector_chain(s.trim()))
                .collect();
            if chains.is_empty() {
                return false;
            }
            if !chains
                .iter()
                .any(|c| self.matches_chain_with_scope(id, c, state, scope, depth + 1))
            {
                return false;
            }
            Some(chains)
        } else {
            None
        };
        let kids = &self.nodes[parent.0].children;
        let mut count = 0usize;
        let mut found = false;
        if from_end {
            for &c in kids.iter().rev() {
                if !matches!(self.nodes[c.0].kind, NodeKind::Element(_)) {
                    continue;
                }
                let matched = match &filter_chains {
                    Some(chains) => {
                        c == id
                            || chains.iter().any(|ch| {
                                self.matches_chain_with_scope(c, ch, state, scope, depth + 1)
                            })
                    }
                    None => true,
                };
                if matched {
                    count += 1;
                }
                if c == id {
                    found = true;
                    break;
                }
            }
        } else {
            for &c in kids {
                if !matches!(self.nodes[c.0].kind, NodeKind::Element(_)) {
                    continue;
                }
                let matched = match &filter_chains {
                    Some(chains) => {
                        c == id
                            || chains.iter().any(|ch| {
                                self.matches_chain_with_scope(c, ch, state, scope, depth + 1)
                            })
                    }
                    None => true,
                };
                if matched {
                    count += 1;
                }
                if c == id {
                    found = true;
                    break;
                }
            }
        }
        found && matches_nth(anb, count)
    }

    fn matches_nth_of_type(&self, id: NodeId, tag: &str, expr: &str, from_end: bool) -> bool {
        let Some(parent) = self.parent_of(id) else {
            return false;
        };
        let kids = &self.nodes[parent.0].children;
        let mut count = 0usize;
        let mut found = false;
        if from_end {
            for &c in kids.iter().rev() {
                if self.elem(c).is_some_and(|ce| ce.tag.eq_ignore_ascii_case(tag)) {
                    count += 1;
                }
                if c == id {
                    found = true;
                    break;
                }
            }
        } else {
            for &c in kids {
                if self.elem(c).is_some_and(|ce| ce.tag.eq_ignore_ascii_case(tag)) {
                    count += 1;
                }
                if c == id {
                    found = true;
                    break;
                }
            }
        }
        found && matches_nth(expr, count)
    }

    fn is_content_editable(&self, id: NodeId) -> bool {
        let mut cur = Some(id);
        while let Some(nid) = cur {
            if let Some(val) = self.elem(nid).and_then(|e| e.get_attr("contenteditable")) {
                let v = val.trim();
                if v.eq_ignore_ascii_case("false") {
                    return false;
                }
                if v.is_empty()
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("plaintext-only")
                {
                    return true;
                }
            }
            cur = self.parent_of(nid);
        }
        false
    }

    fn is_read_write(&self, id: NodeId) -> bool {
        let Some(e) = self.elem(id) else {
            return false;
        };
        if self.is_content_editable(id) {
            return true;
        }
        match e.tag.as_str() {
            "textarea" => e.get_attr("readonly").is_none() && !self.is_control_disabled(id),
            "input" => {
                let non_text = e.get_attr("type").is_some_and(|t| {
                    t.eq_ignore_ascii_case("hidden")
                        || t.eq_ignore_ascii_case("checkbox")
                        || t.eq_ignore_ascii_case("radio")
                        || t.eq_ignore_ascii_case("button")
                        || t.eq_ignore_ascii_case("submit")
                        || t.eq_ignore_ascii_case("reset")
                        || t.eq_ignore_ascii_case("image")
                        || t.eq_ignore_ascii_case("file")
                        || t.eq_ignore_ascii_case("range")
                        || t.eq_ignore_ascii_case("color")
                });
                !non_text && e.get_attr("readonly").is_none() && !self.is_control_disabled(id)
            }
            _ => false,
        }
    }

    fn is_radio_group_checked(&self, id: NodeId) -> bool {
        let Some(e) = self.elem(id) else {
            return false;
        };
        if e.checked {
            return true;
        }
        let Some(name) = e.get_attr("name").filter(|n| !n.is_empty()) else {
            return false;
        };
        let owner = self.form_owner(id);
        self.any_descendant_elem(self.root, |other| {
            self.elem(other).is_some_and(|oe| {
                oe.checked
                    && oe.tag == "input"
                    && oe
                        .get_attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                    && oe.get_attr("name") == Some(name)
            }) && self.form_owner(other) == owner
        })
    }

    fn is_constraint_candidate(&self, id: NodeId) -> bool {
        self.elem(id).is_some_and(|e| {
            matches!(
                e.tag.as_str(),
                "input" | "select" | "textarea" | "form" | "fieldset"
            )
        })
    }

    fn is_control_valid(&self, id: NodeId) -> bool {
        let Some(e) = self.elem(id) else {
            return true;
        };
        match e.tag.as_str() {
            "form" | "fieldset" => !self.any_descendant_elem(id, |cid| {
                self.elem(cid)
                    .is_some_and(|ce| matches!(ce.tag.as_str(), "input" | "select" | "textarea"))
                    && !self.is_control_valid(cid)
            }),
            "input" | "select" | "textarea" => {
                if self.is_control_disabled(id) || e.get_attr("readonly").is_some() {
                    return true;
                }
                let input_type = if e.tag == "input" {
                    e.get_attr("type").unwrap_or("text").to_ascii_lowercase()
                } else {
                    String::new()
                };
                if e.tag == "input"
                    && matches!(
                        input_type.as_str(),
                        "hidden" | "button" | "submit" | "reset" | "image"
                    )
                {
                    return true;
                }
                if e.get_attr("required").is_some() {
                    match e.tag.as_str() {
                        "input" if input_type == "checkbox" => {
                            if !e.checked {
                                return false;
                            }
                        }
                        "input" if input_type == "radio" => {
                            if !self.is_radio_group_checked(id) {
                                return false;
                            }
                        }
                        "select" => {
                            let sel_val = self
                                .selected_option_node(id)
                                .map(|oid| self.option_value(oid))
                                .unwrap_or_default();
                            if sel_val.is_empty() {
                                return false;
                            }
                        }
                        _ => {
                            if e.value.is_empty() {
                                return false;
                            }
                        }
                    }
                }
                if !e.value.is_empty() {
                    if let Some(min_len) = e
                        .get_attr("minlength")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                    {
                        if e.value.chars().count() < min_len {
                            return false;
                        }
                    }
                    if let Some(max_len) = e
                        .get_attr("maxlength")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                    {
                        if e.value.chars().count() > max_len {
                            return false;
                        }
                    }
                    if e.tag == "input" {
                        match input_type.as_str() {
                            "email" => {
                                let Some((local, domain)) = e.value.split_once('@') else {
                                    return false;
                                };
                                if local.is_empty()
                                    || domain.is_empty()
                                    || domain.contains('@')
                                    || e.value.chars().any(char::is_whitespace)
                                {
                                    return false;
                                }
                            }
                            "url" => {
                                if ParsedUrl::parse(&e.value).is_none() {
                                    return false;
                                }
                            }
                            "number" | "range" => {
                                let Ok(num) = e.value.trim().parse::<f64>() else {
                                    return false;
                                };
                                if !num.is_finite() {
                                    return false;
                                }
                                if let Some(min) =
                                    e.get_attr("min").and_then(|v| v.trim().parse::<f64>().ok())
                                {
                                    if num < min {
                                        return false;
                                    }
                                }
                                if let Some(max) =
                                    e.get_attr("max").and_then(|v| v.trim().parse::<f64>().ok())
                                {
                                    if num > max {
                                        return false;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                true
            }
            _ => true,
        }
    }

    fn resolved_lang(&self, id: NodeId) -> Option<&str> {
        let mut cur = Some(id);
        while let Some(nid) = cur {
            if let Some(e) = self.elem(nid) {
                if let Some(lang) = e
                    .get_attr("lang")
                    .or_else(|| e.get_attr("xml:lang"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(lang);
                }
            }
            cur = self.parent_of(nid);
        }
        None
    }

    fn resolved_dir(&self, id: NodeId) -> &'static str {
        let mut cur = Some(id);
        while let Some(nid) = cur {
            if let Some(dir) = self.elem(nid).and_then(|e| e.get_attr("dir")) {
                let d = dir.trim();
                if d.eq_ignore_ascii_case("ltr") {
                    return "ltr";
                }
                if d.eq_ignore_ascii_case("rtl") {
                    return "rtl";
                }
                if d.eq_ignore_ascii_case("auto") {
                    let text = self.text_content(nid);
                    for ch in text.chars() {
                        if is_strong_rtl(ch) {
                            return "rtl";
                        }
                        if is_strong_ltr(ch) {
                            return "ltr";
                        }
                    }
                    return "ltr";
                }
            }
            cur = self.parent_of(nid);
        }
        "ltr"
    }

    fn matches_pseudo(
        &self,
        id: NodeId,
        pseudo: &str,
        state: &MatchState,
        scope: Option<NodeId>,
        depth: usize,
    ) -> bool {
        if depth >= MAX_SEL_DEPTH || pseudo.starts_with(':') {
            return false;
        }
        let (name_raw, arg) = match pseudo.find('(') {
            Some(pos) => (
                &pseudo[..pos],
                pseudo.strip_suffix(')').map(|s| &s[pos + 1..]),
            ),
            None => (pseudo, None),
        };
        let name = name_raw.to_ascii_lowercase();
        let Some(e) = self.elem(id) else { return false };
        match name.as_str() {
            "before" | "after" | "selection" | "placeholder" | "backdrop" | "first-line"
            | "first-letter" | "marker" | "visited" | "target" | "popover-open" | "modal" => false,
            "root" => self.document_element() == Some(id),
            "scope" => scope.map_or_else(|| self.document_element() == Some(id), |s| s == id),
            "hover" => state.hovered.is_some_and(|h| h == id || self.is_ancestor(id, h)),
            "active" => state.active.is_some_and(|a| a == id || self.is_ancestor(id, a)),
            "focus" => state.focused == Some(id),
            "focus-within" => state.focused.is_some_and(|f| f == id || self.is_ancestor(id, f)),
            "focus-visible" => state.focused == Some(id),
            "not" => {
                if depth + 1 >= MAX_SEL_DEPTH {
                    return false;
                }
                let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                !split_selector_list(inner).into_iter().any(|s| {
                    let t = s.trim();
                    !t.is_empty()
                        && parse_selector_chain(t).is_some_and(|chain| {
                            self.matches_chain_with_scope(id, &chain, state, scope, depth + 1)
                        })
                })
            }
            "is" | "where" => {
                if depth + 1 >= MAX_SEL_DEPTH {
                    return false;
                }
                let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                split_selector_list(inner).into_iter().any(|s| {
                    let t = s.trim();
                    !t.is_empty()
                        && parse_selector_chain(t).is_some_and(|chain| {
                            self.matches_chain_with_scope(id, &chain, state, scope, depth + 1)
                        })
                })
            }
            "has" => {
                if depth + 1 >= MAX_SEL_DEPTH {
                    return false;
                }
                let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                split_selector_list(inner).into_iter().any(|raw| {
                    let rel = raw.trim();
                    if rel.is_empty() {
                        return false;
                    }
                    let anchored = format!(":scope {rel}");
                    let Some(chain) = parse_selector_chain(&anchored) else {
                        return false;
                    };
                    if chain.len() < 2 {
                        return false;
                    }
                    if rel.starts_with('+') || rel.starts_with('~') {
                        let Some(p) = self.parent_of(id) else {
                            return false;
                        };
                        let kids = &self.nodes[p.0].children;
                        let Some(idx) = kids.iter().position(|&c| c == id) else {
                            return false;
                        };
                        let stop_after_first = chain[1].0 == Some('+')
                            && chain[2..]
                                .iter()
                                .all(|(c, _)| !matches!(c, Some('+') | Some('~')));
                        for &sib in &kids[idx + 1..] {
                            if !matches!(self.nodes[sib.0].kind, NodeKind::Element(_)) {
                                continue;
                            }
                            if self.matches_chain_with_scope(sib, &chain, state, Some(id), depth + 1) {
                                return true;
                            }
                            if chain.len() > 2
                                && self.any_descendant_elem(sib, |cand| {
                                    self.matches_chain_with_scope(cand, &chain, state, Some(id), depth + 1)
                                })
                            {
                                return true;
                            }
                            if stop_after_first {
                                break;
                            }
                        }
                        false
                    } else if chain.len() == 2 && chain[1].0 == Some('>') {
                        if matches!(e.tag.as_str(), "template" | "noscript") {
                            return false;
                        }
                        self.nodes[id.0].children.iter().any(|&c| {
                            matches!(self.nodes[c.0].kind, NodeKind::Element(_))
                                && self.matches_chain_with_scope(c, &chain, state, Some(id), depth + 1)
                        })
                    } else {
                        self.any_descendant_elem(id, |cand| {
                            self.matches_chain_with_scope(cand, &chain, state, Some(id), depth + 1)
                        })
                    }
                })
            }
            "first-child" => self.parent_of(id).is_some() && self.prev_element_sibling(id).is_none(),
            "last-child" => self.parent_of(id).is_some() && self.next_element_sibling(id).is_none(),
            "only-child" => {
                self.parent_of(id).is_some()
                    && self.prev_element_sibling(id).is_none()
                    && self.next_element_sibling(id).is_none()
            }
            "first-of-type" => {
                self.parent_of(id).is_some() && !self.has_sibling_of_same_tag(id, &e.tag, false)
            }
            "last-of-type" => {
                self.parent_of(id).is_some() && !self.has_sibling_of_same_tag(id, &e.tag, true)
            }
            "only-of-type" => {
                self.parent_of(id).is_some()
                    && !self.has_sibling_of_same_tag(id, &e.tag, false)
                    && !self.has_sibling_of_same_tag(id, &e.tag, true)
            }
            "nth-child" => {
                let Some(expr) = arg else { return false };
                self.matches_nth_child(id, expr, false, state, scope, depth)
            }
            "nth-last-child" => {
                let Some(expr) = arg else { return false };
                self.matches_nth_child(id, expr, true, state, scope, depth)
            }
            "nth-of-type" => {
                let Some(expr) = arg else { return false };
                self.matches_nth_of_type(id, &e.tag, expr, false)
            }
            "nth-last-of-type" => {
                let Some(expr) = arg else { return false };
                self.matches_nth_of_type(id, &e.tag, expr, true)
            }
            "empty" => self.nodes[id.0].children.iter().all(|&c| match &self.nodes[c.0].kind {
                NodeKind::Comment(_) => true,
                NodeKind::Text(t) => t.is_empty(),
                _ => false,
            }),
            "disabled" => {
                matches!(
                    e.tag.as_str(),
                    "button" | "input" | "select" | "textarea" | "option" | "optgroup" | "fieldset"
                ) && self.is_control_disabled(id)
            }
            "enabled" => {
                matches!(
                    e.tag.as_str(),
                    "button" | "input" | "select" | "textarea" | "option" | "optgroup" | "fieldset"
                ) && !self.is_control_disabled(id)
            }
            "checked" => e.checked || (e.tag == "option" && e.get_attr("selected").is_some()),
            "link" | "any-link" => matches!(e.tag.as_str(), "a" | "area") && e.get_attr("href").is_some(),
            "placeholder-shown" => {
                matches!(e.tag.as_str(), "input" | "textarea")
                    && e.get_attr("placeholder").is_some_and(|p| !p.is_empty())
                    && e.value.is_empty()
            }
            "host" => {
                if self.nodes[id.0].shadow_root.is_none() {
                    return false;
                }
                match arg {
                    None => true,
                    Some(raw) => {
                        if depth + 1 >= MAX_SEL_DEPTH {
                            return false;
                        }
                        let inner = raw.trim();
                        !inner.is_empty()
                            && self.matches_selector_with_state_depth(id, inner, state, depth + 1)
                    }
                }
            }
            "host-context" => {
                if self.nodes[id.0].shadow_root.is_none() || depth + 1 >= MAX_SEL_DEPTH {
                    return false;
                }
                let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                let mut cur = Some(id);
                let mut steps = 0usize;
                while let Some(cand) = cur {
                    if steps >= self.nodes.len() {
                        break;
                    }
                    steps += 1;
                    if self.matches_selector_with_state_depth(cand, inner, state, depth + 1) {
                        return true;
                    }
                    cur = self.parent_or_shadow_host(cand);
                }
                false
            }
            "open" => matches!(e.tag.as_str(), "details" | "dialog") && e.get_attr("open").is_some(),
            "defined" => {
                !e.tag.contains('-')
                    || self.defined_custom_tags.contains(&e.tag)
                    || (e.tag.bytes().any(|b| b.is_ascii_uppercase())
                        && self.defined_custom_tags.contains(&e.tag.to_ascii_lowercase()))
            }
            "read-write" => self.is_read_write(id),
            "read-only" => !self.is_read_write(id),
            "required" => is_form_constraint_field(e) && e.get_attr("required").is_some(),
            "optional" => is_form_constraint_field(e) && e.get_attr("required").is_none(),
            "valid" => self.is_constraint_candidate(id) && self.is_control_valid(id),
            "invalid" => self.is_constraint_candidate(id) && !self.is_control_valid(id),
            "indeterminate" => match e.tag.as_str() {
                "progress" => e.get_attr("value").is_none(),
                "input" => {
                    let ty = e.get_attr("type").unwrap_or("");
                    if ty.eq_ignore_ascii_case("radio") {
                        !self.is_radio_group_checked(id)
                    } else if ty.eq_ignore_ascii_case("checkbox") {
                        e.get_attr("indeterminate").is_some()
                    } else {
                        false
                    }
                }
                _ => false,
            },
            "lang" => {
                let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                let Some(actual) = self.resolved_lang(id) else {
                    return false;
                };
                inner.split(',').any(|raw| {
                    let pat = raw
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .trim();
                    if pat.is_empty() {
                        return false;
                    }
                    if pat == "*" {
                        return true;
                    }
                    actual.eq_ignore_ascii_case(pat)
                        || (actual.len() > pat.len()
                            && actual.as_bytes()[pat.len()] == b'-'
                            && actual[..pat.len()].eq_ignore_ascii_case(pat))
                })
            }
            "dir" => {
                let Some(want) = arg.map(|s| s.trim().to_ascii_lowercase()) else {
                    return false;
                };
                (want == "ltr" || want == "rtl") && self.resolved_dir(id) == want
            }
            _ => false,
        }
    }

    pub fn closest_tag(&self, mut id: NodeId, tag: &str) -> Option<NodeId> {
        loop {
            if self.elem(id).is_some_and(|e| e.tag.eq_ignore_ascii_case(tag)) {
                return Some(id);
            }
            id = self.nodes[id.0].parent?;
        }
    }

    pub fn is_control_disabled(&self, id: NodeId) -> bool {
        let Some(e) = self.elem(id) else {
            return false;
        };
        if e.get_attr("disabled").is_some() {
            return true;
        }
        let mut cur = self.parent_of(id);
        while let Some(anc) = cur {
            if let Some(ae) = self.elem(anc) {
                if ae.tag == "optgroup" && ae.get_attr("disabled").is_some() {
                    return true;
                }
                if ae.tag == "fieldset" && ae.get_attr("disabled").is_some() {
                    let first_legend = self
                        .element_children_of(anc)
                        .into_iter()
                        .find(|&c| self.elem(c).is_some_and(|ce| ce.tag == "legend"));
                    let in_first_legend =
                        first_legend.is_some_and(|leg| leg == id || self.is_ancestor(leg, id));
                    if !in_first_legend {
                        return true;
                    }
                }
            }
            cur = self.parent_of(anc);
        }
        false
    }

    pub fn set_file_input(&mut self, id: NodeId, files: Vec<SelectedFile>) {
        let next_val = files
            .first()
            .map(|f| format!("C:\\fakepath\\{}", f.name))
            .unwrap_or_default();
        if files.is_empty() {
            self.file_inputs.remove(&id);
        } else {
            self.file_inputs.insert(id, files);
        }
        if let Some(e) = self.elem_mut(id) {
            e.value = next_val;
        }
        self.record_style_inval(StyleInval::SelfOnly(id));
        self.mark_style_dirty(id);
        self.mark_layout_dirty(id);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
    }

    pub fn get_file_input(&self, id: NodeId) -> &[SelectedFile] {
        self.file_inputs.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn form_owner(&self, id: NodeId) -> Option<NodeId> {
        let e = self.elem(id)?;
        if let Some(fid) = e.get_attr("form").filter(|s| !s.is_empty()) {
            let target = self.get_element_by_id(fid)?;
            return self
                .elem(target)
                .is_some_and(|te| te.tag == "form")
                .then_some(target);
        }
        self.closest_tag(id, "form")
    }

    pub fn set_radio_checked(&mut self, id: NodeId, checked: bool) {
        let radio_name = {
            let Some(e) = self.elem_mut(id) else {
                return;
            };
            e.checked = checked;
            if checked
                && e.tag == "input"
                && e.get_attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
            {
                e.get_attr("name")
                    .filter(|n| !n.is_empty())
                    .map(String::from)
            } else {
                None
            }
        };
        if let Some(name) = radio_name {
            let owner = self.form_owner(id);
            let siblings: Vec<NodeId> = self
                .iter_elements(self.root)
                .into_iter()
                .filter(|&other| {
                    other != id
                        && self.elem(other).is_some_and(|oe| {
                            oe.tag == "input"
                                && oe
                                    .get_attr("type")
                                    .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                                && oe.get_attr("name") == Some(name.as_str())
                        })
                        && self.form_owner(other) == owner
                })
                .collect();
            for other in siblings {
                if let Some(oe) = self.elem_mut(other) {
                    oe.checked = false;
                }
                self.record_style_inval(StyleInval::SelfOnly(other));
                self.mark_style_dirty(other);
                self.mark_layout_dirty(other);
            }
        }
        self.record_style_inval(StyleInval::SelfOnly(id));
        self.mark_style_dirty(id);
        self.mark_layout_dirty(id);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
    }

    fn select_option_nodes(&self, sel_id: NodeId) -> Vec<NodeId> {
        self.iter_elements(sel_id)
            .into_iter()
            .filter(|&oid| oid != sel_id && self.elem(oid).is_some_and(|oe| oe.tag == "option"))
            .collect()
    }

    fn option_value(&self, oid: NodeId) -> String {
        let Some(oe) = self.elem(oid) else {
            return String::new();
        };
        oe.get_attr("value")
            .map(String::from)
            .unwrap_or_else(|| self.text_content(oid).trim().to_string())
    }

    pub fn set_select_index(&mut self, sel_id: NodeId, idx: usize) -> bool {
        if !self.elem(sel_id).is_some_and(|e| e.tag == "select") {
            return false;
        }
        let opts = self.select_option_nodes(sel_id);
        let Some(&oid) = opts.get(idx) else {
            return false;
        };
        let val = self.option_value(oid);
        if let Some(e) = self.elem_mut(sel_id) {
            e.value = val;
            e.selected_option = Some(oid);
        } else {
            return false;
        }
        self.record_style_inval(StyleInval::SelfOnly(sel_id));
        self.mark_style_dirty(sel_id);
        self.mark_layout_dirty(sel_id);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        true
    }

    pub fn set_select_value(&mut self, sel_id: NodeId, val: &str) -> bool {
        if !self.elem(sel_id).is_some_and(|e| e.tag == "select") {
            return false;
        }
        let opts = self.select_option_nodes(sel_id);
        let picked = opts
            .iter()
            .copied()
            .find(|&oid| self.option_value(oid) == val)
            .or_else(|| {
                if !val.is_empty() {
                    opts.iter()
                        .copied()
                        .find(|&oid| self.text_content(oid).trim() == val)
                } else {
                    None
                }
            });
        let Some(oid) = picked else {
            return false;
        };
        let opt_val = self.option_value(oid);
        if let Some(e) = self.elem_mut(sel_id) {
            e.value = opt_val;
            e.selected_option = Some(oid);
        } else {
            return false;
        }
        self.record_style_inval(StyleInval::SelfOnly(sel_id));
        self.mark_style_dirty(sel_id);
        self.mark_layout_dirty(sel_id);
        self.mutation_ver = self.mutation_ver.wrapping_add(1);
        true
    }

    pub fn selected_option_node(&self, sel_id: NodeId) -> Option<NodeId> {
        let e = self.elem(sel_id)?;
        let opts = self.select_option_nodes(sel_id);
        if opts.is_empty() {
            return None;
        }
        if let Some(oid) = e.selected_option {
            if opts.contains(&oid) && self.option_value(oid) == e.value {
                return Some(oid);
            }
        }
        if !e.value.is_empty() {
            if let Some(oid) = opts
                .iter()
                .copied()
                .find(|&oid| self.option_value(oid) == e.value)
                .or_else(|| {
                    opts.iter()
                        .copied()
                        .find(|&oid| self.text_content(oid).trim() == e.value)
                })
            {
                return Some(oid);
            }
        }
        if let Some(pos) = opts.iter().rposition(|&oid| {
            !self.is_control_disabled(oid)
                && self.elem(oid).is_some_and(|oe| oe.get_attr("selected").is_some())
        }) {
            return Some(opts[pos]);
        }
        opts.into_iter().find(|&oid| !self.is_control_disabled(oid))
    }

    pub fn collect_form_entries(&self, form: NodeId, submit_btn: Option<NodeId>) -> Vec<(String, FormFieldValue)> {
        let mut out = Vec::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if !matches!(e.tag.as_str(), "input" | "textarea" | "select" | "button") {
                continue;
            }
            if self.form_owner(id) != Some(form) || self.is_control_disabled(id) {
                continue;
            }
            let Some(name) = e.get_attr("name").filter(|n| !n.is_empty()) else { continue };
            match e.tag.as_str() {
                "input" => {
                    let kind = e.get_attr("type").unwrap_or("text").to_ascii_lowercase();
                    match kind.as_str() {
                        "file" => {
                            for sf in self.get_file_input(id) {
                                out.push((name.to_string(), FormFieldValue::File(sf.clone())));
                            }
                        }
                        "checkbox" | "radio" => {
                            if e.checked {
                                let v = if e.value.is_empty() { "on" } else { &e.value };
                                out.push((name.to_string(), FormFieldValue::Text(v.to_string())));
                            }
                        }
                        "submit" | "button" | "reset" | "image" => {
                            if submit_btn == Some(id) {
                                out.push((name.to_string(), FormFieldValue::Text(e.value.clone())));
                            }
                        }
                        _ => out.push((name.to_string(), FormFieldValue::Text(e.value.clone()))),
                    }
                }
                "textarea" => out.push((name.to_string(), FormFieldValue::Text(e.value.clone()))),
                "button" => {
                    if submit_btn == Some(id) {
                        out.push((name.to_string(), FormFieldValue::Text(e.value.clone())));
                    }
                }
                "select" => {
                    if let Some(oid) = self.selected_option_node(id) {
                        if !self.is_control_disabled(oid) {
                            out.push((name.to_string(), FormFieldValue::Text(self.option_value(oid))));
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn collect_form_data(&self, form: NodeId, submit_btn: Option<NodeId>) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for id in self.iter_elements(self.root) {
            let Some(e) = self.elem(id) else { continue };
            if !matches!(e.tag.as_str(), "input" | "textarea" | "select" | "button") {
                continue;
            }
            if self.form_owner(id) != Some(form) || self.is_control_disabled(id) {
                continue;
            }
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
                    if let Some(oid) = self.selected_option_node(id) {
                        if !self.is_control_disabled(oid) {
                            out.push((name.to_string(), self.option_value(oid)));
                        }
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
        let mut anc = Some(body);
        while let Some(n) = anc {
            if self.elem(n).is_some_and(is_untranslatable_elem) {
                return out;
            }
            anc = self.parent_of(n);
        }
        let mut stack = vec![body];
        while let Some(id) = stack.pop() {
            match &self.nodes[id.0].kind {
                NodeKind::Element(e) if is_untranslatable_elem(e) => {}
                NodeKind::Text(t)
                    if t.trim().len() >= 2 && t.chars().any(char::is_alphabetic) =>
                {
                    out.push((id, t.clone()))
                }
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchState {
    pub hovered: Option<NodeId>,
    pub focused: Option<NodeId>,
    pub active: Option<NodeId>,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SimpleCompound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<(String, Option<String>, Option<String>, bool)>,
    pub pseudos: Vec<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SelectorKey {
    Id(String),
    Class(String),
    Tag(String),
    Universal,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CompiledSelector {
    pub parts: Vec<(Option<char>, SimpleCompound)>,
    pub key: SelectorKey,
    pub pseudo_el: Option<String>,
    pub pseudo_arg: Option<String>,
    pub sub_pseudo_el: Option<String>,
    pub ancestor_bloom: u64,
    pub sel_flags: u16,
}

fn compute_selector_flags(parts: &[(Option<char>, SimpleCompound)], depth: usize) -> u16 {
    if depth >= 8 {
        return 0;
    }
    let mut flags = 0u16;
    for (comb, comp) in parts {
        if matches!(comb, Some('+' | '~')) {
            flags |= SEL_FLAG_SIBLING;
        }
        for pseudo in &comp.pseudos {
            let (name_raw, arg) = match pseudo.find('(') {
                Some(pos) => (
                    &pseudo[..pos],
                    pseudo.strip_suffix(')').map(|s| &s[pos + 1..]),
                ),
                None => (pseudo.as_str(), None),
            };
            let pname = name_raw.to_ascii_lowercase();
            match pname.as_str() {
                "first-child"
                | "last-child"
                | "only-child"
                | "first-of-type"
                | "last-of-type"
                | "only-of-type"
                | "nth-child"
                | "nth-last-child"
                | "nth-of-type"
                | "nth-last-of-type" => flags |= SEL_FLAG_POSITIONAL,
                "has" => {
                    flags |= SEL_FLAG_HAS;
                    if let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                        for raw_rel in split_selector_list(inner) {
                            let rel = raw_rel.trim();
                            if rel.is_empty() {
                                continue;
                            }
                            let anchored = format!(":scope {rel}");
                            if let Some(chain) = parse_selector_chain(&anchored) {
                                flags |= compute_selector_flags(&chain, depth + 1);
                            }
                        }
                    }
                }
                "empty" => flags |= SEL_FLAG_EMPTY,
                "hover" | "focus" | "active" | "focus-within" | "focus-visible" => {
                    flags |= SEL_FLAG_STATE;
                }
                "host" | "host-context" => {
                    flags |= SEL_FLAG_HOST;
                    if let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                        for sub in split_selector_list(inner) {
                            let t = sub.trim();
                            if !t.is_empty() {
                                if let Some(chain) = parse_selector_chain(t) {
                                    flags |= compute_selector_flags(&chain, depth + 1);
                                }
                            }
                        }
                    }
                }
                "not" | "is" | "where" => {
                    if let Some(inner) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                        for sub in split_selector_list(inner) {
                            let t = sub.trim();
                            if !t.is_empty() {
                                if let Some(chain) = parse_selector_chain(t) {
                                    flags |= compute_selector_flags(&chain, depth + 1);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    flags
}

fn compile_single_selector(raw: &str) -> Option<CompiledSelector> {
    let (base, pseudo_el, pseudo_arg, sub_pseudo_el) = strip_compiled_pseudo_element(raw)?;
    let parts = parse_selector_chain(base.trim())?;
    let (_, last) = parts.last()?;
    let key = if let Some(ref id) = last.id {
        SelectorKey::Id(id.clone())
    } else if let Some(cls) = last.classes.first() {
        SelectorKey::Class(cls.clone())
    } else if let Some(ref tag) = last.tag {
        if tag == "*" {
            SelectorKey::Universal
        } else {
            SelectorKey::Tag(tag.clone())
        }
    } else {
        SelectorKey::Universal
    };
    let mut ancestor_bloom = 0u64;
    for k in 0..parts.len().saturating_sub(1) {
        if matches!(parts[k + 1].0, Some(' ') | Some('>')) {
            let comp = &parts[k].1;
            if let Some(ref tag) = comp.tag {
                if tag != "*" && !tag.is_empty() {
                    ancestor_bloom |= bloom_hash_feature(b'T', tag);
                }
            }
            if let Some(ref id) = comp.id {
                if !id.is_empty() {
                    ancestor_bloom |= bloom_hash_feature(b'#', id);
                }
            }
            for cls in &comp.classes {
                if !cls.is_empty() {
                    ancestor_bloom |= bloom_hash_feature(b'.', cls);
                }
            }
            for (attr_name, _, _, _) in &comp.attrs {
                if !attr_name.is_empty() {
                    ancestor_bloom |= bloom_hash_feature(b'[', attr_name);
                }
            }
        }
    }
    let sel_flags = compute_selector_flags(&parts, 0);
    Some(CompiledSelector {
        parts,
        key,
        pseudo_el,
        pseudo_arg,
        sub_pseudo_el,
        ancestor_bloom,
        sel_flags,
    })
}

#[allow(dead_code)]
pub fn compile_selector_list(sel_list: &str) -> Vec<CompiledSelector> {
    let mut out = Vec::new();
    for raw_part in split_selector_list(sel_list) {
        let raw = raw_part.trim();
        if raw.is_empty() {
            continue;
        }
        if let Some(sel) = compile_single_selector(raw) {
            out.push(sel);
        }
    }
    out
}

pub(crate) fn compile_selector_list_with_raw<'a>(
    sel_list: &'a str,
) -> Vec<(&'a str, CompiledSelector)> {
    let mut out = Vec::new();
    for raw_part in split_selector_list(sel_list) {
        let raw = raw_part.trim();
        if raw.is_empty() {
            continue;
        }
        if let Some(sel) = compile_single_selector(raw) {
            out.push((raw, sel));
        }
    }
    out
}

#[allow(dead_code)]
fn strip_compiled_pseudo_element(
    raw: &str,
) -> Option<(
    std::borrow::Cow<'_, str>,
    Option<String>,
    Option<String>,
    Option<String>,
)> {
    let bytes = raw.as_bytes();
    let mut quote: Option<u8> = None;
    let mut parens = 0i32;
    let mut brackets = 0i32;
    let mut last_single_colon: Option<usize> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 1;
            if i < bytes.len() {
                i += raw[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if let Some(q) = quote {
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'"' | b'\'' => quote = Some(bytes[i]),
            b'(' => parens += 1,
            b')' => parens = (parens - 1).max(0),
            b'[' => brackets += 1,
            b']' => brackets = (brackets - 1).max(0),
            b':' if parens == 0 && brackets == 0 => {
                if bytes.get(i + 1) == Some(&b':') {
                    let name_start = i + 2;
                    let mut end = name_start;
                    while end < bytes.len() && is_ident_char(bytes[end]) {
                        end += 1;
                    }
                    if end == name_start {
                        return None;
                    }
                    let name = raw[name_start..end].to_ascii_lowercase();
                    if name.starts_with('-') {
                        return None;
                    }
                    let mut pseudo_arg: Option<String> = None;
                    if end < bytes.len() && bytes[end] == b'(' {
                        let arg_start = end + 1;
                        let mut depth = 1i32;
                        let mut pquote: Option<u8> = None;
                        end += 1;
                        while end < bytes.len() && depth > 0 {
                            if bytes[end] == b'\\' {
                                end += 1;
                                if end < bytes.len() {
                                    end += raw[end..].chars().next().map_or(1, char::len_utf8);
                                }
                                continue;
                            }
                            if let Some(pq) = pquote {
                                if bytes[end] == pq {
                                    pquote = None;
                                }
                                end += 1;
                                continue;
                            }
                            match bytes[end] {
                                b'"' | b'\'' => pquote = Some(bytes[end]),
                                b'(' => depth += 1,
                                b')' => depth -= 1,
                                _ => {}
                            }
                            end += 1;
                        }
                        if depth != 0 {
                            return None;
                        }
                        let inner = raw[arg_start..end - 1].trim();
                        if !inner.is_empty() {
                            pseudo_arg = Some(inner.to_string());
                        }
                    }
                    if end != bytes.len() {
                        if name == "slotted" {
                            let tail = &raw[end..];
                            let (tail_base, tail_pseudo_el, _tail_arg, tail_sub) =
                                strip_compiled_pseudo_element(tail)?;
                            if tail_sub.is_some() {
                                return None;
                            }
                            let sub_pseudo_el = match tail_pseudo_el.as_deref() {
                                None => None,
                                Some("before") | Some("after") | Some("placeholder") => {
                                    tail_pseudo_el
                                }
                                Some(_) => return None,
                            };
                            let tail_qual = tail_base.trim();
                            if !tail_qual.is_empty() && tail_qual != "*" {
                                let merged = match pseudo_arg.as_deref() {
                                    Some(inner) => split_selector_list(inner)
                                        .into_iter()
                                        .map(|s| s.trim())
                                        .filter(|s| !s.is_empty())
                                        .map(|s| format!("{s}{tail_qual}"))
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                    None => format!("*{tail_qual}"),
                                };
                                pseudo_arg = (!merged.is_empty()).then_some(merged);
                            }
                            return Some((
                                pseudo_el_base(&raw[..i]),
                                Some(name),
                                pseudo_arg,
                                sub_pseudo_el,
                            ));
                        }
                        return None;
                    }
                    return Some((pseudo_el_base(&raw[..i]), Some(name), pseudo_arg, None));
                }
                last_single_colon = Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    if let Some(pos) = last_single_colon {
        let tail = &raw[pos + 1..];
        if tail.eq_ignore_ascii_case("before")
            || tail.eq_ignore_ascii_case("after")
            || tail.eq_ignore_ascii_case("first-line")
            || tail.eq_ignore_ascii_case("first-letter")
        {
            return Some((
                pseudo_el_base(&raw[..pos]),
                Some(tail.to_ascii_lowercase()),
                None,
                None,
            ));
        }
    }
    Some((std::borrow::Cow::Borrowed(raw), None, None, None))
}

#[allow(dead_code)]
fn pseudo_el_base(prefix: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        std::borrow::Cow::Borrowed("*")
    } else if prefix
        .as_bytes()
        .last()
        .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'+' | b'~'))
    {
        std::borrow::Cow::Owned(format!("{prefix}*"))
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    }
}

fn is_has_pseudo(pseudo: &str) -> bool {
    pseudo.len() >= 4
        && pseudo.as_bytes()[..3].eq_ignore_ascii_case(b"has")
        && pseudo.as_bytes()[3] == b'('
}

fn split_nth_of(expr: &str) -> (&str, Option<&str>) {
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    while i + 2 <= bytes.len() {
        if i > 0
            && bytes[i - 1].is_ascii_whitespace()
            && bytes[i..i + 2].eq_ignore_ascii_case(b"of")
            && (i + 2 == bytes.len() || !is_ident_char(bytes[i + 2]))
        {
            return (expr[..i].trim(), Some(expr[i + 2..].trim()));
        }
        i += 1;
    }
    (expr.trim(), None)
}

fn is_form_constraint_field(e: &ElemData) -> bool {
    match e.tag.as_str() {
        "select" | "textarea" => true,
        "input" => !e.get_attr("type").is_some_and(|t| {
            t.eq_ignore_ascii_case("hidden")
                || t.eq_ignore_ascii_case("button")
                || t.eq_ignore_ascii_case("submit")
                || t.eq_ignore_ascii_case("reset")
                || t.eq_ignore_ascii_case("image")
        }),
        _ => false,
    }
}

fn is_strong_rtl(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

fn is_strong_ltr(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(c as u32, 0x00C0..=0x02B8 | 0x0370..=0x058F | 0x0900..=0x1FFF | 0x2C00..=0xD7FF)
}

fn stylesheet_media_applicable(media: &str) -> bool {
    let m = media.trim().to_ascii_lowercase();
    if m.is_empty() {
        return true;
    }
    m.split(',').any(|raw_clause| {
        let clause = raw_clause.trim();
        if clause.is_empty() {
            return false;
        }
        if let Some(rest) = clause.strip_prefix("not ") {
            let first = rest.trim().split_whitespace().next().unwrap_or("");
            return !matches!(first, "all" | "screen");
        }
        let body = clause.strip_prefix("only ").map(str::trim).unwrap_or(clause);
        let first = body.split_whitespace().next().unwrap_or("");
        !matches!(
            first,
            "print" | "speech" | "aural" | "braille" | "embossed" | "projection" | "tty"
        )
    })
}

fn is_supported_img_mime(raw: &str) -> (bool, bool) {
    let mime = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.is_empty() {
        return (true, true);
    }
    if !mime.starts_with("image/") {
        return (false, false);
    }
    let supported = matches!(
        mime.as_str(),
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/svg+xml"
            | "image/tiff"
    );
    (true, supported)
}

fn pick_srcset_candidate(srcset: &str, dpr: f32) -> Option<(String, f32)> {
    let b = srcset.as_bytes();
    let mut i = 0usize;
    let mut cands: Vec<(&str, f32, f32)> = Vec::new();
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let url_start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let raw_url = &srcset[url_start..i];
        if raw_url.ends_with(',') {
            let url = raw_url.trim_end_matches(',');
            if !url.is_empty() {
                cands.push((url, 1.0, 1.0));
            }
            continue;
        }
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let desc_start = i;
        let mut parens = 0i32;
        while i < b.len() {
            match b[i] {
                b'(' => parens += 1,
                b')' => parens = (parens - 1).max(0),
                b',' if parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let desc = srcset[desc_start..i].trim();
        if i < b.len() && b[i] == b',' {
            i += 1;
        }
        if raw_url.is_empty() {
            continue;
        }
        let parsed_pair = if desc.is_empty() {
            Some((1.0f32, 1.0f32))
        } else {
            let mut parsed = None;
            for tok in desc.split_whitespace() {
                let tl = tok.to_ascii_lowercase();
                if let Some(num) = tl.strip_suffix('x') {
                    if let Ok(v) = num.parse::<f32>() {
                        if v.is_finite() && v > 0.0 {
                            parsed = Some((v, v));
                            break;
                        }
                    }
                } else if let Some(num) = tl.strip_suffix('w') {
                    if let Ok(v) = num.parse::<f32>() {
                        if v.is_finite() && v > 0.0 {
                            parsed = Some((v / 800.0, 1.0));
                            break;
                        }
                    }
                }
            }
            parsed
        };
        if let Some((sc, density)) = parsed_pair {
            cands.push((raw_url, sc, density));
        }
    }
    if cands.is_empty() {
        return None;
    }
    let target = if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 };
    let mut best_ge: Option<(&str, f32, f32)> = None;
    let mut best_lt: Option<(&str, f32, f32)> = None;
    for (url, sc, density) in cands {
        if sc >= target {
            if best_ge.is_none_or(|(_, bsc, _)| sc < bsc) {
                best_ge = Some((url, sc, density));
            }
        } else if best_lt.is_none_or(|(_, bsc, _)| sc > bsc) {
            best_lt = Some((url, sc, density));
        }
    }
    best_ge.or(best_lt).map(|(u, _, d)| (u.to_string(), d))
}

fn is_untranslatable_elem(e: &ElemData) -> bool {
    matches!(
        e.tag.as_str(),
        "script"
            | "style"
            | "noscript"
            | "textarea"
            | "code"
            | "pre"
            | "svg"
            | "input"
            | "select"
            | "option"
            | "kbd"
            | "samp"
            | "var"
            | "math"
            | "canvas"
            | "iframe"
            | "audio"
            | "video"
    ) || e
        .get_attr("translate")
        .is_some_and(|v| v.eq_ignore_ascii_case("no"))
        || e.has_class("notranslate")
        || e
            .get_attr("contenteditable")
            .is_some_and(|v| !v.eq_ignore_ascii_case("false"))
}

fn split_selector_list(sel: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = sel.as_bytes();
    let mut start = 0usize;
    let mut parens = 0i32;
    let mut brackets = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 1;
            if i < b.len() {
                i += sel[i..].chars().next().map_or(1, char::len_utf8);
            }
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
            b',' if parens == 0 && brackets == 0 => {
                out.push(&sel[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < sel.len() {
        out.push(&sel[start..]);
    }
    out
}

fn matches_nth(expr: &str, idx: usize) -> bool {
    let cleaned: String = expr
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if cleaned == "odd" {
        return idx % 2 == 1;
    }
    if cleaned == "even" {
        return idx % 2 == 0;
    }
    let i = idx as i64;
    if let Some((a_str, b_str)) = cleaned.split_once('n') {
        let a = match a_str {
            "" | "+" => 1i32,
            "-" => -1i32,
            s => match s.parse::<i32>() {
                Ok(v) => v,
                Err(_) => return false,
            },
        };
        let b = if b_str.is_empty() {
            0i32
        } else {
            match b_str.parse::<i32>() {
                Ok(v) => v,
                Err(_) => return false,
            }
        };
        let diff = i - (b as i64);
        let a64 = a as i64;
        if a64 == 0 {
            return diff == 0;
        }
        diff % a64 == 0 && diff / a64 >= 0
    } else {
        cleaned.parse::<i32>().is_ok_and(|n| n > 0 && i == n as i64)
    }
}

fn parse_selector_chain(sel: &str) -> Option<Vec<(Option<char>, SimpleCompound)>> {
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
        if matches!(bytes[i], b'>' | b'+' | b'~') {
            if out.is_empty() || matches!(pending_comb, Some('>' | '+' | '~')) {
                return None;
            }
            pending_comb = Some(bytes[i] as char);
            i += 1;
            continue;
        }
        let mut comp = SimpleCompound::default();
        let mut matched_any = false;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'>' | b'+' | b'~')
        {
            let is_first = !matched_any;
            matched_any = true;
            match bytes[i] {
                b'#' => {
                    i += 1;
                    let ident = read_css_ident(sel, &mut i);
                    if ident.is_empty() {
                        return None;
                    }
                    comp.id = Some(ident);
                }
                b'.' => {
                    i += 1;
                    let cls = read_css_ident(sel, &mut i);
                    if cls.is_empty() {
                        return None;
                    }
                    comp.classes.push(cls);
                }
                b'[' => {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    let mut attr = String::new();
                    while i < bytes.len()
                        && !bytes[i].is_ascii_whitespace()
                        && !matches!(bytes[i], b'=' | b'^' | b'$' | b'*' | b'~' | b'|' | b']')
                    {
                        if bytes[i] == b'\\' {
                            read_css_escape(sel, &mut i, &mut attr);
                        } else if is_ident_char(bytes[i]) || bytes[i] == b':' || bytes[i] >= 0x80 {
                            if let Some(ch) = sel[i..].chars().next() {
                                attr.push(ch);
                                i += ch.len_utf8();
                            } else {
                                break;
                            }
                        } else {
                            return None;
                        }
                    }
                    let attr = attr.to_ascii_lowercase();
                    if attr.is_empty() {
                        return None;
                    }
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    let (mut op, mut val, mut ci) = (None, None, false);
                    if i < bytes.len() && bytes[i] != b']' {
                        let op_start = i;
                        if i + 1 < bytes.len()
                            && matches!(bytes[i], b'^' | b'$' | b'*' | b'~' | b'|')
                            && bytes[i + 1] == b'='
                        {
                            op = Some(sel[op_start..i + 2].to_string());
                            i += 2;
                        } else if bytes[i] == b'=' {
                            op = Some("=".to_string());
                            i += 1;
                        } else {
                            return None;
                        }
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        let quote = (i < bytes.len() && matches!(bytes[i], b'"' | b'\''))
                            .then(|| bytes[i]);
                        let mut parsed_val = String::new();
                        if let Some(q) = quote {
                            i += 1;
                            let mut closed = false;
                            while i < bytes.len() {
                                if bytes[i] == q {
                                    i += 1;
                                    closed = true;
                                    break;
                                }
                                if bytes[i] == b'\\' {
                                    if i + 1 < bytes.len()
                                        && matches!(bytes[i + 1], b'\n' | b'\r' | b'\x0C')
                                    {
                                        i += if bytes[i + 1] == b'\r'
                                            && bytes.get(i + 2) == Some(&b'\n')
                                        {
                                            3
                                        } else {
                                            2
                                        };
                                    } else {
                                        read_css_escape(sel, &mut i, &mut parsed_val);
                                    }
                                } else if let Some(ch) = sel[i..].chars().next() {
                                    parsed_val.push(ch);
                                    i += ch.len_utf8();
                                } else {
                                    break;
                                }
                            }
                            if !closed {
                                return None;
                            }
                        } else {
                            while i < bytes.len()
                                && bytes[i] != b']'
                                && !bytes[i].is_ascii_whitespace()
                            {
                                if bytes[i] == b'\\' {
                                    read_css_escape(sel, &mut i, &mut parsed_val);
                                } else if let Some(ch) = sel[i..].chars().next() {
                                    parsed_val.push(ch);
                                    i += ch.len_utf8();
                                } else {
                                    break;
                                }
                            }
                            if parsed_val.is_empty() {
                                return None;
                            }
                        }
                        val = Some(parsed_val);
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if i < bytes.len() && matches!(bytes[i], b'i' | b'I' | b's' | b'S') {
                            let flag = bytes[i];
                            let mut j = i + 1;
                            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                                j += 1;
                            }
                            if j < bytes.len() && bytes[j] == b']' {
                                ci = matches!(flag, b'i' | b'I');
                                i = j;
                            } else {
                                return None;
                            }
                        }
                    }
                    if i >= bytes.len() || bytes[i] != b']' {
                        return None;
                    }
                    i += 1;
                    comp.attrs.push((attr, op, val, ci));
                }
                b':' => {
                    i += 1;
                    let start = i;
                    if i < bytes.len() && bytes[i] == b':' {
                        i += 1;
                    }
                    let name_start = i;
                    while i < bytes.len() && is_ident_char(bytes[i]) {
                        i += 1;
                    }
                    if i == name_start {
                        return None;
                    }
                    if i < bytes.len() && bytes[i] == b'(' {
                        let mut depth = 1i32;
                        let mut quote: Option<u8> = None;
                        i += 1;
                        while i < bytes.len() && depth > 0 {
                            if bytes[i] == b'\\' {
                                i += 1;
                                if i < bytes.len() {
                                    i += sel[i..].chars().next().map_or(1, char::len_utf8);
                                }
                                continue;
                            }
                            if let Some(q) = quote {
                                if bytes[i] == q {
                                    quote = None;
                                }
                                i += 1;
                                continue;
                            }
                            match bytes[i] {
                                b'"' | b'\'' => quote = Some(bytes[i]),
                                b'(' => depth += 1,
                                b')' => depth -= 1,
                                _ => {}
                            }
                            i += 1;
                        }
                        if depth != 0 {
                            return None;
                        }
                    }
                    comp.pseudos.push(sel[start..i].to_string());
                }
                b'*' => {
                    if !is_first {
                        return None;
                    }
                    i += 1;
                    comp.tag = Some("*".to_string());
                }
                _ => {
                    if !is_first {
                        return None;
                    }
                    let start = i;
                    let tag = read_css_ident(sel, &mut i);
                    if i == start || tag.is_empty() {
                        return None;
                    }
                    comp.tag = Some(tag.to_ascii_lowercase());
                }
            }
        }
        if matched_any {
            out.push((pending_comb.take(), comp));
        }
    }
    if out.is_empty() || matches!(pending_comb, Some('>' | '+' | '~')) {
        return None;
    }
    Some(out)
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

fn read_css_escape(sel: &str, i: &mut usize, out: &mut String) {
    let bytes = sel.as_bytes();
    if *i >= bytes.len() || bytes[*i] != b'\\' {
        return;
    }
    *i += 1;
    if *i >= bytes.len() {
        return;
    }
    if bytes[*i].is_ascii_hexdigit() {
        let mut val = 0u32;
        let mut count = 0usize;
        while *i < bytes.len() && count < 6 && bytes[*i].is_ascii_hexdigit() {
            val = val * 16 + (bytes[*i] as char).to_digit(16).unwrap_or(0);
            *i += 1;
            count += 1;
        }
        if *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
            if bytes[*i] == b'\r' && bytes.get(*i + 1) == Some(&b'\n') {
                *i += 2;
            } else {
                *i += 1;
            }
        }
        out.push(char::from_u32(val).filter(|_| val != 0).unwrap_or('\u{FFFD}'));
    } else if let Some(ch) = sel[*i..].chars().next() {
        out.push(ch);
        *i += ch.len_utf8();
    }
}

fn read_css_ident(sel: &str, i: &mut usize) -> String {
    let bytes = sel.as_bytes();
    let mut out = String::new();
    while *i < bytes.len() {
        let b = bytes[*i];
        if b == b'\\' {
            read_css_escape(sel, i, &mut out);
        } else if is_ident_char(b) || b >= 0x80 {
            if let Some(ch) = sel[*i..].chars().next() {
                out.push(ch);
                *i += ch.len_utf8();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    out
}

fn replace_current_color<'a>(val: &'a str, hex: &str) -> std::borrow::Cow<'a, str> {
    const NEEDLE: &[u8] = b"currentcolor";
    let bytes = val.as_bytes();
    if bytes.len() < NEEDLE.len() {
        return std::borrow::Cow::Borrowed(val);
    }
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut i = 0usize;
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            let buf = out.get_or_insert_with(|| String::with_capacity(val.len()));
            buf.push_str(&val[last..i]);
            buf.push_str(hex);
            i += NEEDLE.len();
            last = i;
        } else {
            i += 1;
        }
    }
    if let Some(mut buf) = out {
        buf.push_str(&val[last..]);
        std::borrow::Cow::Owned(buf)
    } else {
        std::borrow::Cow::Borrowed(val)
    }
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

fn is_svg_def_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("defs")
        || tag.eq_ignore_ascii_case("symbol")
        || tag.eq_ignore_ascii_case("linearGradient")
        || tag.eq_ignore_ascii_case("radialGradient")
        || tag.eq_ignore_ascii_case("clipPath")
        || tag.eq_ignore_ascii_case("mask")
        || tag.eq_ignore_ascii_case("pattern")
        || tag.eq_ignore_ascii_case("filter")
        || tag.eq_ignore_ascii_case("marker")
        || tag.eq_ignore_ascii_case("style")
        || tag.eq_ignore_ascii_case("title")
        || tag.eq_ignore_ascii_case("desc")
        || tag.eq_ignore_ascii_case("metadata")
}

fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn is_valid_svg_xml_attr_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let is_name_start = |ch: char| ch.is_ascii_alphabetic() || ch == '_' || ch as u32 >= 0xC0;
    let is_name_char = |ch: char| {
        ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') || ch as u32 >= 0xC0
    };
    if let Some((prefix, local)) = name.split_once(':') {
        if local.is_empty() || local.contains(':') {
            return false;
        }
        let mut lchars = local.chars();
        if !lchars.next().is_some_and(is_name_start) || !lchars.all(is_name_char) {
            return false;
        }
        prefix == "xlink" || prefix == "xml" || (prefix == "xmlns" && local == "xlink")
    } else {
        let mut chars = name.chars();
        chars.next().is_some_and(is_name_start) && chars.all(is_name_char)
    }
}

fn is_html_layout_svg_root_css_prop(prop: &str) -> bool {
    let p = prop.trim();
    p.eq_ignore_ascii_case("display")
        || p.eq_ignore_ascii_case("width")
        || p.eq_ignore_ascii_case("height")
        || p.eq_ignore_ascii_case("pointer-events")
        || p.eq_ignore_ascii_case("position")
        || p.eq_ignore_ascii_case("vertical-align")
        || p.eq_ignore_ascii_case("cursor")
        || p.eq_ignore_ascii_case("box-sizing")
        || p.eq_ignore_ascii_case("user-select")
        || p.eq_ignore_ascii_case("-webkit-user-select")
        || starts_with_ascii_ci(p, "margin")
        || starts_with_ascii_ci(p, "padding")
        || starts_with_ascii_ci(p, "max-")
        || starts_with_ascii_ci(p, "min-")
        || starts_with_ascii_ci(p, "flex")
        || starts_with_ascii_ci(p, "overflow")
        || starts_with_ascii_ci(p, "transition")
        || starts_with_ascii_ci(p, "animation")
}

fn rewrite_svg_style_attr<'a>(val: &'a str, strip_html_layout: bool) -> std::borrow::Cow<'a, str> {
    let bytes = val.as_bytes();
    let has_paint = bytes.windows(4).any(|w| w.eq_ignore_ascii_case(b"fill"))
        || bytes.windows(6).any(|w| w.eq_ignore_ascii_case(b"stroke"));
    if !has_paint && !strip_html_layout {
        return std::borrow::Cow::Borrowed(val);
    }
    let mut has_fill_op = false;
    let mut has_stroke_op = false;
    for decl in val.split(';') {
        if let Some((prop, _)) = decl.split_once(':') {
            let p = prop.trim();
            if p.eq_ignore_ascii_case("fill-opacity") {
                has_fill_op = true;
            } else if p.eq_ignore_ascii_case("stroke-opacity") {
                has_stroke_op = true;
            }
        }
    }
    let mut changed = false;
    let mut out = String::with_capacity(val.len() + 24);
    let mut first = true;
    for decl in val.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((prop, raw_v)) = trimmed.split_once(':') {
            let p = prop.trim();
            let v = raw_v.trim();
            if strip_html_layout && is_html_layout_svg_root_css_prop(p) {
                changed = true;
                continue;
            }
            if p.eq_ignore_ascii_case("fill") || p.eq_ignore_ascii_case("stroke") {
                let v_clean = if v.len() >= 10
                    && v.is_char_boundary(v.len() - 10)
                    && v[v.len() - 10..].eq_ignore_ascii_case("!important")
                {
                    v[..v.len() - 10].trim()
                } else {
                    v
                };
                let (paint, alpha) = crate::web::css::split_svg_paint(v_clean);
                if alpha.is_some() || paint.as_ref() != v_clean {
                    changed = true;
                    if !first {
                        out.push_str("; ");
                    }
                    first = false;
                    out.push_str(p);
                    out.push_str(": ");
                    out.push_str(&paint);
                    if let Some(a) = alpha {
                        let is_fill = p.eq_ignore_ascii_case("fill");
                        if (is_fill && !has_fill_op) || (!is_fill && !has_stroke_op) {
                            let op_name = if is_fill { "fill-opacity" } else { "stroke-opacity" };
                            let _ = std::fmt::Write::write_fmt(
                                &mut out,
                                format_args!("; {op_name}: {a:.3}"),
                            );
                        }
                    }
                    continue;
                }
            }
        }
        if !first {
            out.push_str("; ");
        }
        first = false;
        out.push_str(trimmed);
    }
    if changed {
        std::borrow::Cow::Owned(out)
    } else {
        std::borrow::Cow::Borrowed(val)
    }
}

pub(crate) fn svg_tag_name(tag: &str) -> &str {
    match tag {
        "lineargradient" => "linearGradient",
        "radialgradient" => "radialGradient",
        "clippath" => "clipPath",
        "textpath" => "textPath",
        "foreignobject" => "foreignObject",
        "fegaussianblur" => "feGaussianBlur",
        "fecolormatrix" => "feColorMatrix",
        "feblend" => "feBlend",
        "fecomposite" => "feComposite",
        "feflood" => "feFlood",
        "feoffset" => "feOffset",
        "femerge" => "feMerge",
        "femergenode" => "feMergeNode",
        other => other,
    }
}

pub(crate) fn svg_attr_name(name: &str) -> &str {
    match name {
        "viewbox" => "viewBox",
        "preserveaspectratio" => "preserveAspectRatio",
        "gradientunits" => "gradientUnits",
        "gradienttransform" => "gradientTransform",
        "spreadmethod" => "spreadMethod",
        "clippathunits" => "clipPathUnits",
        "patternunits" => "patternUnits",
        "patterncontentunits" => "patternContentUnits",
        "patterntransform" => "patternTransform",
        "markerwidth" => "markerWidth",
        "markerheight" => "markerHeight",
        "refx" => "refX",
        "refy" => "refY",
        "markerunits" => "markerUnits",
        "stddeviation" => "stdDeviation",
        "basefrequency" => "baseFrequency",
        "numoctaves" => "numOctaves",
        "stitchtiles" => "stitchTiles",
        "tablevalues" => "tableValues",
        "pathlength" => "pathLength",
        "textlength" => "textLength",
        "lengthadjust" => "lengthAdjust",
        "startoffset" => "startOffset",
        other => other,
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

    #[test]
    fn script_tags_and_media_dom_extraction() {
        let doc = html::parse_html(
            r#"<html><head><title>Media</title>
            <script type="module" src="app.mjs"></script>
            <script defer src="lib.js"></script>
            <script async src="stat.js"></script></head>
            <body><figure><figcaption>Clip One</figcaption>
            <video width="1280" height="720"><source src="/v/clip.mp4" type="video/mp4"></video>
            </figure><audio src="https://cdn.example/a.m3u8"></audio></body></html>"#,
        );
        let base = ParsedUrl::parse("https://example.com/page/").unwrap();
        let scripts = doc.scripts(&base);
        assert_eq!(scripts.len(), 3);
        assert!(scripts[0].is_module);
        assert!(scripts[1].is_defer);
        assert!(scripts[2].is_async);

        let json = doc.extract_media_dom_json(&base, "MadifyTest").unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["__madify_media"], true);
        assert_eq!(v["items"].as_array().unwrap().len(), 2);
        assert_eq!(v["items"][0]["src"], "https://example.com/v/clip.mp4");
        assert_eq!(v["items"][0]["t"], "Clip One");
        assert_eq!(v["items"][0]["p"], false);
        assert_eq!(v["items"][1]["kind"], "hls");
    }

    #[test]
    fn base_href_combinators_and_pseudos() {
        let doc = html::parse_html(
            r#"<html><head><base href="https://example.com/app/"></head>
            <body>
              <div id="wrap" title="a b" data-x="a,b">
                <p id="p1" class="lead"><a id="lnk" href="/go">Go</a></p>
                <span id="s1">One</span>
                <p id="p2" class="note">Two</p>
                <em id="e1"></em>
                <input id="chk" type="checkbox" checked disabled>
                <input id="txt" type="text">
              </div>
            </body></html>"#,
        );
        assert_eq!(doc.base_href().as_deref(), Some("https://example.com/app/"));

        let html_el = doc.document_element().unwrap();
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let p1 = doc.get_element_by_id("p1").unwrap();
        let lnk = doc.get_element_by_id("lnk").unwrap();
        let p2 = doc.get_element_by_id("p2").unwrap();
        let e1 = doc.get_element_by_id("e1").unwrap();
        let chk = doc.get_element_by_id("chk").unwrap();
        let txt = doc.get_element_by_id("txt").unwrap();

        assert!(doc.matches_selector(html_el, ":root"));
        assert!(!doc.matches_selector(wrap, ":root"));
        assert!(doc.matches_selector(wrap, "[title=\"a b\"][data-x=\"a,b\"]"));
        assert!(doc.matches_selector(p2, "span + p"));
        assert!(doc.matches_selector(p2, "p.lead ~ p.note"));
        assert!(doc.matches_selector(p1, "p:first-child"));
        assert!(doc.matches_selector(txt, "input:last-child"));
        assert!(doc.matches_selector(p2, "div > :nth-child(odd)"));
        assert!(doc.matches_selector(p2, "p:not(.lead)"));
        assert!(doc.matches_selector(p2, ":is(span, p.note)"));
        assert!(doc.matches_selector(p1, ":where(.lead)"));
        assert!(doc.matches_selector(e1, ":empty"));
        assert!(!doc.matches_selector(p1, ":empty"));
        assert!(doc.matches_selector(chk, ":checked:disabled"));
        assert!(doc.matches_selector(txt, ":enabled"));
        assert!(doc.matches_selector(lnk, ":link:any-link"));
        assert!(!doc.matches_selector(p1, "p::before"));
        assert!(!doc.matches_selector(p1, "p:before"));
        assert!(!doc.matches_selector(p1, "p:unknown-pseudo"));
        assert!(doc.matches_selector_with_state(wrap, "div:hover", Some(lnk), None, None));
        assert!(doc.matches_selector_with_state(p1, "p:hover", Some(lnk), None, None));
        assert!(doc.matches_selector_with_state(txt, "input:focus", None, Some(txt), None));
        assert!(!doc.matches_selector_with_state(p2, "div:hover", Some(lnk), None, None));
    }

    #[test]
    fn namespaces_shadow_dom_mutations_canvas_and_svg() {
        let mut doc = Document::new();
        let svg_ns = "http://www.w3.org/2000/svg";
        let svg = doc.create_element_ns(Some(svg_ns), "svg");
        assert_eq!(doc.elem(svg).unwrap().ns.as_deref(), Some(svg_ns));
        let cloned_svg = doc.clone_node(svg, false);
        assert_eq!(doc.elem(cloned_svg).unwrap().ns.as_deref(), Some(svg_ns));
        let empty_ns_div = doc.create_element_ns(Some(""), "div");
        assert_eq!(doc.elem(empty_ns_div).unwrap().ns, None);

        let host_open = doc.create_element("div", Vec::new());
        let host_closed = doc.create_element("div", Vec::new());
        let txt = doc.create_text("hello");
        assert_eq!(doc.attach_shadow(txt, true), None);
        let sr_open = doc.attach_shadow(host_open, true).unwrap();
        assert_eq!(doc.shadow_root_of(host_open), Some((sr_open, true)));
        assert_eq!(doc.attach_shadow(host_open, false), None);
        let sr_closed = doc.attach_shadow(host_closed, false).unwrap();
        assert_eq!(doc.shadow_root_of(host_closed), Some((sr_closed, false)));

        let span = doc.create_element("span", Vec::new());
        doc.append_child(host_open, span);
        assert!(doc.mutations.is_empty());

        doc.mutation_logging = true;
        let p = doc.create_element("p", Vec::new());
        doc.append_child(host_open, p);
        let em = doc.create_element("em", Vec::new());
        doc.insert_before(host_open, em, Some(p));
        doc.set_attr(p, "data-k", "1");
        doc.add_class(p, "a");
        doc.remove_class(p, "a");
        doc.remove_attr(p, "data-k");
        doc.set_text_data(txt, "world");
        doc.set_text_content(p, "inside");
        doc.set_inner_html(p, "<b>bold</b>");
        doc.remove_node(em);
        doc.clear_children(host_open);

        assert!(doc.mutations.iter().any(|m| matches!(m, DomMutation::ChildList { target, added, .. } if *target == host_open && added == &vec![p])));
        assert!(doc.mutations.iter().any(|m| matches!(m, DomMutation::Attributes { target, name, old_value } if *target == p && name == "data-k" && old_value.is_none())));
        assert!(doc.mutations.iter().any(|m| matches!(m, DomMutation::Attributes { target, name, old_value } if *target == p && name == "class" && old_value.as_deref() == Some("a"))));
        assert!(doc.mutations.iter().any(|m| matches!(m, DomMutation::CharacterData { target, old_value } if *target == txt && old_value == "hello")));
        assert!(doc.mutations.iter().any(|m| matches!(m, DomMutation::ChildList { target, removed, .. } if *target == host_open && removed == &vec![em])));

        let cb = CanvasBuffer::new(10, 0);
        assert_eq!((cb.width, cb.height, cb.pixels.len()), (10, 1, 10));
        let cb_max = CanvasBuffer::new(9000, 2);
        assert_eq!((cb_max.width, cb_max.height, cb_max.pixels.len()), (4096, 2, 8192));
        doc.canvases.insert(host_open, cb);
        assert!(doc.canvases.contains_key(&host_open));

        doc.set_attr(svg, "viewBox", "0 0 100 100");
        let defs = doc.create_element_ns(Some(svg_ns), "defs");
        let grad = doc.create_element_ns(Some(svg_ns), "linearGradient");
        doc.set_attr(grad, "gradientUnits", "userSpaceOnUse");
        let stop = doc.create_element_ns(Some(svg_ns), "stop");
        doc.set_attr(stop, "xlink:href", "#base");
        let title = doc.create_element_ns(Some(svg_ns), "title");
        let title_text = doc.create_text("A < B & \"C\"");
        doc.append_child(title, title_text);
        doc.append_child(grad, stop);
        doc.append_child(defs, grad);
        doc.append_child(svg, defs);
        doc.append_child(svg, title);

        let xml = doc.serialize_svg_xml(svg);
        assert_eq!(
            xml,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\"><defs><linearGradient gradientUnits=\"userSpaceOnUse\"><stop xlink:href=\"#base\"/></linearGradient></defs><title>A &lt; B &amp; &quot;C&quot;</title></svg>"
        );
    }

    #[test]
    fn wave2a_selectors_inert_text_media_svg_mutations_and_shadow_styles() {
        let doc = html::parse_html(
            r#"<html><head>
              <link rel="icon" type="image/svg+xml" href="/fav.svg">
              <link rel="icon" href="/fav.png">
              <template><style>.inert{}</style><script>bad()</script><link rel="stylesheet" href="/t.css"><div id="in-tpl">x</div></template>
              <noscript><style>.nojs{}</style><link rel="stylesheet" href="/n.css"><span id="in-ns">y</span></noscript>
            </head><body>
              <div id="tw" class="hover:bg-blue-500 w-1/2 bg-[#fff]">
                <p lang="en-US" data-x="AbC">First</p>
                <span class="dot">Dot</span>
                <p id="second-p">Second</p>
              </div>
              <div id="scope-host"><span id="direct"></span><p><em id="nested"></em></p></div>
              <div translate="no">Skip translate</div>
              <div class="notranslate"><span>Skip class</span></div>
              <div contenteditable>Skip editable</div>
              <p><kbd>Ctrl</kbd><span>12345</span><span>!@#</span><span>Hello world</span></p>
              <div data-e2e="recommend-list-item-container">
                <div><div data-e2e="video-desc">TikTok Clip Desc</div></div>
                <div><div><div><video id="ttv" src="blob:https://www.tiktok.com/abc-123"></video></div></div></div>
              </div>
            </body></html>"#,
        );
        let base = ParsedUrl::parse("https://example.com/").unwrap();

        assert_eq!(
            doc.favicon_urls(&base),
            vec!["https://example.com/fav.png", "https://example.com/fav.svg"]
        );
        assert!(doc.inline_styles().is_empty());
        assert!(doc.stylesheet_urls(&base).is_empty());
        assert!(doc.scripts(&base).is_empty());
        assert!(doc.get_element_by_id("in-tpl").is_none());
        assert!(doc.get_element_by_id("in-ns").is_none());
        assert!(doc.query_selector(doc.root, "#in-tpl").is_none());
        assert!(doc.query_selector_all(doc.root, "#in-ns").is_empty());
        assert!(doc.iter_elements(doc.root).iter().all(|&n| doc.get_attr(n, "id") != Some("in-tpl")));

        let tw = doc.get_element_by_id("tw").unwrap();
        assert_eq!(doc.query_selector(doc.root, r".hover\:bg-blue-500"), Some(tw));
        assert_eq!(doc.query_selector(doc.root, r".w-1\/2"), Some(tw));
        assert_eq!(doc.query_selector(doc.root, r".bg-\[\#fff\]"), Some(tw));
        assert_eq!(doc.query_selector(doc.root, r".w-1\/2#tw"), Some(tw));
        assert_eq!(doc.query_selector_all(doc.root, r#"[lang|="en"]"#).len(), 1);
        assert_eq!(doc.query_selector_all(doc.root, r#"[data-x="AbC" i]"#).len(), 1);
        assert_eq!(doc.query_selector_all(doc.root, r#"[data-x="abc" i]"#).len(), 1);
        assert_eq!(doc.query_selector_all(doc.root, r#"[data-x="abc"]"#).len(), 0);

        let second_p = doc.get_element_by_id("second-p").unwrap();
        assert_eq!(doc.query_selector(tw, "p:nth-of-type(2)"), Some(second_p));
        assert!(doc.matches_selector(second_p, "p:last-of-type"));
        assert!(doc.matches_selector(doc.query_selector(tw, "span").unwrap(), "span:only-of-type"));
        assert!(doc.matches_selector(second_p, "p:nth-last-child(1)"));
        let scope_host = doc.get_element_by_id("scope-host").unwrap();
        assert_eq!(doc.query_selector(scope_host, ":scope > span"), doc.get_element_by_id("direct"));
        assert!(doc.matches_selector(scope_host, "div:has(span)"));
        assert!(doc.matches_selector(scope_host, "div:has(> span)"));
        assert!(!doc.matches_selector(scope_host, "div:has(> em)"));
        assert!(doc.matches_selector(tw, "div:has(p)"));
        assert!(doc.matches_selector_with_state(tw, "div:focus-within", None, Some(second_p), None));
        assert!(doc.matches_selector_with_state(second_p, "p:focus-visible", None, Some(second_p), None));
        assert!(!doc.matches_selector_with_state(tw, "div:active", None, Some(second_p), None));

        let texts: Vec<String> = doc
            .collect_text_nodes()
            .into_iter()
            .map(|(_, t)| t.trim().to_string())
            .collect();
        assert!(texts.iter().any(|t| t == "Hello world"));
        assert!(!texts.iter().any(|t| t.contains("Skip translate")));
        assert!(!texts.iter().any(|t| t.contains("Skip class")));
        assert!(!texts.iter().any(|t| t.contains("Skip editable")));
        assert!(!texts.iter().any(|t| t.contains("Ctrl")));
        assert!(!texts.iter().any(|t| t.contains("12345")));

        let ttv = doc.get_element_by_id("ttv").unwrap();
        let mut states = HashMap::new();
        states.insert(ttv, (12.5, true, 1080, 1920));
        let media_json = doc
            .extract_media_dom_json_with_states(&base, "UA", Some(&states))
            .unwrap();
        let mv: serde_json::Value = serde_json::from_str(&media_json).unwrap();
        assert_eq!(mv["items"][0]["src"], "blob:https://www.tiktok.com/abc-123");
        assert_eq!(mv["items"][0]["w"], 1080);
        assert_eq!(mv["items"][0]["h"], 1920);
        assert_eq!(mv["items"][0]["d"], 12.5);
        assert_eq!(mv["items"][0]["p"], true);
        assert_eq!(mv["items"][0]["t"], "TikTok Clip Desc");

        let mut d2 = Document::new();
        let svg = d2.create_element("svg", vec![("fill".into(), "currentColor".into())]);
        let path = d2.create_element("path", vec![("stroke".into(), "CURRENTCOLOR".into())]);
        d2.append_child(svg, path);
        let colored = d2.serialize_svg_xml_with_color(svg, "#123456");
        assert!(colored.contains("color=\"#123456\""));
        assert!(colored.contains("fill=\"#123456\""));
        assert!(colored.contains("stroke=\"#123456\""));
        assert!(!colored.to_ascii_lowercase().contains("currentcolor"));

        let container = d2.create_element("div", Vec::new());
        d2.mutation_logging = true;
        d2.set_inner_html(container, "<ul><li><span>a</span></li><li><b>b</b></li></ul>");
        assert_eq!(d2.mutations.len(), 1);
        assert!(matches!(&d2.mutations[0], DomMutation::ChildList { target, .. } if *target == container));

        let sr = d2.attach_shadow(container, true).unwrap();
        let outer_style = d2.create_element("style", Vec::new());
        d2.set_text_content(outer_style, ".outer{color:blue}");
        d2.append_child(container, outer_style);
        let inner_style = d2.create_element("style", Vec::new());
        d2.set_text_content(inner_style, ".inner{color:red}");
        d2.append_child(sr, inner_style);
        assert_eq!(d2.shadow_styles(sr), vec![".inner{color:red}"]);
    }

    #[test]
    fn wave1b_active_select_default_meta_refresh_and_find_anchor() {
        let doc = html::parse_html(
            r#"<html><head>
              <meta HTTP-EQUIV="Refresh" content="7; URL='https://example.com/next?a=1'">
            </head><body>
              <div id="outer"><p id="inner">Hit</p><span id="sib">Other</span></div>
              <a name="legacy-sec">Legacy</a>
              <div id="café">Encoded</div>
              <form id="f">
                <select name="s1">
                  <option disabled value="skip">Skip</option>
                  <option>  First Label  </option>
                  <option value="two">Two</option>
                </select>
                <select name="s2">
                  <option value="a">A</option>
                  <option selected value="b">B</option>
                </select>
              </form>
            </body></html>"#,
        );
        let outer = doc.get_element_by_id("outer").unwrap();
        let inner = doc.get_element_by_id("inner").unwrap();
        let sib = doc.get_element_by_id("sib").unwrap();
        assert!(doc.matches_selector_with_state(inner, "p:active", None, None, Some(inner)));
        assert!(doc.matches_selector_with_state(outer, "div:active", None, None, Some(inner)));
        assert!(!doc.matches_selector_with_state(sib, "span:active", None, None, Some(inner)));
        assert!(!doc.matches_selector_with_state(outer, "div:active", None, None, None));

        let form = doc.get_element_by_id("f").unwrap();
        assert_eq!(
            doc.collect_form_data(form, None),
            vec![("s1".into(), "First Label".into()), ("s2".into(), "b".into())]
        );

        assert_eq!(
            doc.meta_refresh(),
            Some((7, Some("https://example.com/next?a=1".into())))
        );
        let delay_only = html::parse_html(r#"<html><head><meta http-equiv="refresh" content="5"></head></html>"#);
        assert_eq!(delay_only.meta_refresh(), Some((5, None)));
        let semi_only = html::parse_html(r#"<html><head><meta http-equiv="refresh" content="0;"></head></html>"#);
        assert_eq!(semi_only.meta_refresh(), Some((0, None)));
        let dquoted = html::parse_html(r#"<html><head><meta http-equiv="refresh" content="3; url=&quot;https://ex.org/&quot;"></head></html>"#);
        assert_eq!(dquoted.meta_refresh(), Some((3, Some("https://ex.org/".into()))));

        assert_eq!(doc.find_anchor("outer"), Some(outer));
        assert_eq!(doc.find_anchor("#outer"), Some(outer));
        assert_eq!(doc.find_anchor("legacy-sec"), doc.query_selector(doc.root, r#"a[name="legacy-sec"]"#));
        assert_eq!(doc.find_anchor("caf%C3%A9"), doc.get_element_by_id("café"));
        assert_eq!(doc.find_anchor("missing"), None);
    }

    #[test]
    fn wave1b_pass2_img_srcset_disabled_fieldset_meta_ms_and_media() {
        let doc = html::parse_html(
            r##"<html><head>
              <meta http-equiv="refresh" content="0.5, url=https://example.com/fast">
            </head><body>
              <picture>
                <source type="application/pdf" srcset="bad.pdf 1x">
                <source type="image/avif" srcset="hero.avif 1x">
                <source type="image/webp" srcset="hero-1x.webp 1x, hero-2x.webp 2x">
                <img id="pic-img" src="hero-fallback.jpg">
              </picture>
              <picture>
                <source type="image/avif" srcset="only.avif 1x">
                <img id="avif-fallback" src="  plain.png  ">
              </picture>
              <img id="srcset-w" srcset="s.jpg 400w, m.jpg 800w, l.jpg 1600w" src="old.jpg">
              <img id="srcset-data" srcset="data:image/png;base64,AAA 1x, data:image/png;base64,BBB 2x">
              <form id="frm">
                <fieldset id="fs" disabled>
                  <legend><span><input id="in-leg" name="leg" value="ok"></span></legend>
                  <legend><input id="in-leg2" name="leg2" value="skip"></legend>
                  <input id="in-fs" name="fs_in" value="no">
                  <textarea id="ta-fs" name="fs_ta">nope</textarea>
                  <select id="sel-fs" name="fs_sel"><option value="x">X</option></select>
                  <button id="btn-fs" name="fs_btn" value="go">Go</button>
                </fieldset>
                <input id="in-dis" name="dis" value="no" disabled>
                <select id="sel-og" name="og">
                  <optgroup disabled><option id="opt-dis" value="a" selected>A</option></optgroup>
                  <option id="opt-ok" value="b">B</option>
                </select>
              </form>
              <video id="mse-v"></video>
              <audio id="blob-a" src="blob:https://example.com/aud-1"></audio>
            </body></html>"##,
        );

        let pic_img = doc.get_element_by_id("pic-img").unwrap();
        assert_eq!(doc.effective_img_src(pic_img, 1.0).as_deref(), Some("hero-1x.webp"));
        assert_eq!(doc.effective_img_src(pic_img, 2.0).as_deref(), Some("hero-2x.webp"));

        let avif_fb = doc.get_element_by_id("avif-fallback").unwrap();
        assert_eq!(doc.effective_img_src(avif_fb, 1.0).as_deref(), Some("plain.png"));

        let sw = doc.get_element_by_id("srcset-w").unwrap();
        assert_eq!(doc.effective_img_src(sw, 1.0).as_deref(), Some("m.jpg"));
        assert_eq!(doc.effective_img_src(sw, 2.0).as_deref(), Some("l.jpg"));

        let sd = doc.get_element_by_id("srcset-data").unwrap();
        assert_eq!(doc.effective_img_src(sd, 2.0).as_deref(), Some("data:image/png;base64,BBB"));

        let in_leg = doc.get_element_by_id("in-leg").unwrap();
        let in_leg2 = doc.get_element_by_id("in-leg2").unwrap();
        let in_fs = doc.get_element_by_id("in-fs").unwrap();
        let opt_dis = doc.get_element_by_id("opt-dis").unwrap();
        let opt_ok = doc.get_element_by_id("opt-ok").unwrap();
        assert!(!doc.is_control_disabled(in_leg));
        assert!(doc.is_control_disabled(in_leg2));
        assert!(doc.is_control_disabled(in_fs));
        assert!(doc.is_control_disabled(opt_dis));
        assert!(!doc.is_control_disabled(opt_ok));
        assert!(doc.matches_selector(in_leg, ":enabled"));
        assert!(!doc.matches_selector(in_leg, ":disabled"));
        assert!(doc.matches_selector(in_leg2, ":disabled"));
        assert!(doc.matches_selector(in_fs, ":disabled"));
        assert!(doc.matches_selector(opt_dis, ":disabled"));

        let frm = doc.get_element_by_id("frm").unwrap();
        let btn_fs = doc.get_element_by_id("btn-fs").unwrap();
        assert_eq!(
            doc.collect_form_data(frm, Some(btn_fs)),
            vec![("leg".into(), "ok".into()), ("og".into(), "b".into())]
        );

        assert_eq!(
            doc.meta_refresh_ms(),
            Some((500, Some("https://example.com/fast".into())))
        );
        assert_eq!(
            doc.meta_refresh(),
            Some((1, Some("https://example.com/fast".into())))
        );

        let base = ParsedUrl::parse("https://example.com/").unwrap();
        let mse_v = doc.get_element_by_id("mse-v").unwrap();
        let blob_a = doc.get_element_by_id("blob-a").unwrap();
        let mut states = HashMap::new();
        states.insert(mse_v, (0.0, false, 0, 0));
        states.insert(blob_a, (45.0, true, 0, 0));
        let media_json = doc
            .extract_media_dom_json_with_states(&base, "UA", Some(&states))
            .unwrap();
        let mv: serde_json::Value = serde_json::from_str(&media_json).unwrap();
        let items = mv["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["src"], "");
        assert_eq!(items[0]["kind"], "video");
        assert_eq!(items[1]["src"], "blob:https://example.com/aud-1");
        assert_eq!(items[1]["kind"], "audio");
        assert_eq!(items[1]["p"], true);
    }

    #[test]
    fn pass3_wave1b_form_owner_radio_select_file_and_density() {
        let mut doc = html::parse_html(
            r##"<!doctype html><html><body>
              <input id="before" name="a" value="1" form="f1">
              <div id="not-form"></div>
              <form id="f1">
                <input id="inside" name="b" value="2">
                <input id="reassigned" name="c" value="3" form="f2">
                <input id="bad-owner" name="d" value="4" form="not-form">
                <input id="missing-owner" name="e" value="5" form="does-not-exist">
                <input id="empty-owner" name="f" value="6" form="">
                <input id="rf1" type="radio" name="grp" value="f1a" checked>
                <input id="rf2" type="radio" name="grp" value="f1b">
                <select id="sel" name="choice">
                  <option id="opt-empty" value="">None</option>
                  <option id="opt-1" value="one" selected>One</option>
                  <option id="opt-2" value="two" selected>Two</option>
                </select>
                <input id="fi" type="file" name="upload">
              </form>
              <form id="f2">
                <input id="rf3" type="radio" name="grp" value="f2a" checked>
              </form>
              <input id="after" name="g" value="7" form="f1">
              <input id="ext-radio" type="radio" name="grp" value="f1ext" form="f1">
              <input id="loose1" type="radio" name="grp" value="l1" checked>
              <input id="loose2" type="radio" name="grp" value="l2">
              <picture>
                <source type="image/webp" srcset="pic1.webp 1x, pic2.webp 2x">
                <img id="img-pic" src="fallback.jpg">
              </picture>
              <img id="img-2x" srcset="hi.png 2x" src="lo.png">
              <img id="img-w" srcset="a.jpg 800w, b.jpg 1600w" src="c.jpg">
              <img id="img-plain" src="plain.png">
            </body></html>"##,
        );

        let f1 = doc.get_element_by_id("f1").unwrap();
        let f2 = doc.get_element_by_id("f2").unwrap();
        let before = doc.get_element_by_id("before").unwrap();
        let inside = doc.get_element_by_id("inside").unwrap();
        let reassigned = doc.get_element_by_id("reassigned").unwrap();
        let bad_owner = doc.get_element_by_id("bad-owner").unwrap();
        let missing_owner = doc.get_element_by_id("missing-owner").unwrap();
        let empty_owner = doc.get_element_by_id("empty-owner").unwrap();
        let after = doc.get_element_by_id("after").unwrap();
        let loose1 = doc.get_element_by_id("loose1").unwrap();
        let loose2 = doc.get_element_by_id("loose2").unwrap();
        let rf1 = doc.get_element_by_id("rf1").unwrap();
        let rf2 = doc.get_element_by_id("rf2").unwrap();
        let rf3 = doc.get_element_by_id("rf3").unwrap();
        let ext_radio = doc.get_element_by_id("ext-radio").unwrap();
        let sel = doc.get_element_by_id("sel").unwrap();
        let opt_empty = doc.get_element_by_id("opt-empty").unwrap();
        let opt_2 = doc.get_element_by_id("opt-2").unwrap();
        let fi = doc.get_element_by_id("fi").unwrap();

        assert_eq!(doc.form_owner(before), Some(f1));
        assert_eq!(doc.form_owner(inside), Some(f1));
        assert_eq!(doc.form_owner(reassigned), Some(f2));
        assert_eq!(doc.form_owner(bad_owner), None);
        assert_eq!(doc.form_owner(missing_owner), None);
        assert_eq!(doc.form_owner(empty_owner), Some(f1));
        assert_eq!(doc.form_owner(after), Some(f1));
        assert_eq!(doc.form_owner(loose1), None);

        assert_eq!(doc.selected_option_node(sel), Some(opt_2));
        assert_eq!(
            doc.collect_form_data(f1, None),
            vec![
                ("a".into(), "1".into()),
                ("b".into(), "2".into()),
                ("f".into(), "6".into()),
                ("grp".into(), "f1a".into()),
                ("choice".into(), "two".into()),
                ("upload".into(), "".into()),
                ("g".into(), "7".into()),
            ]
        );
        assert_eq!(
            doc.collect_form_data(f2, None),
            vec![("c".into(), "3".into()), ("grp".into(), "f2a".into())]
        );

        doc.set_radio_checked(loose2, true);
        assert!(!doc.elem(loose1).unwrap().checked);
        assert!(doc.elem(loose2).unwrap().checked);
        assert!(doc.elem(loose1).unwrap().get_attr("checked").is_some());
        assert!(doc.elem(loose2).unwrap().get_attr("checked").is_none());
        assert!(doc.elem(rf1).unwrap().checked);
        assert!(doc.elem(rf3).unwrap().checked);

        doc.set_radio_checked(ext_radio, true);
        assert!(!doc.elem(rf1).unwrap().checked);
        assert!(!doc.elem(rf2).unwrap().checked);
        assert!(doc.elem(ext_radio).unwrap().checked);
        assert!(doc.elem(rf1).unwrap().get_attr("checked").is_some());
        assert!(doc.elem(rf3).unwrap().checked);
        assert!(doc.elem(loose2).unwrap().checked);

        assert!(doc.set_select_index(sel, 0));
        assert_eq!(doc.selected_option_node(sel), Some(opt_empty));
        assert_eq!(doc.elem(sel).unwrap().value, "");
        assert!(!doc.set_select_index(sel, 99));
        let f1_after_empty = doc.collect_form_data(f1, None);
        assert!(f1_after_empty.contains(&("choice".into(), "".into())));

        assert!(doc.set_select_value(sel, "one"));
        assert_eq!(doc.elem(sel).unwrap().value, "one");
        assert!(doc.set_select_value(sel, ""));
        assert_eq!(doc.selected_option_node(sel), Some(opt_empty));
        assert!(!doc.set_select_value(sel, "missing"));

        let v0 = doc.mutation_ver;
        doc.set_file_input(
            fi,
            vec![SelectedFile {
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                bytes: vec![1, 2, 3],
            }],
        );
        assert_eq!(doc.mutation_ver, v0.wrapping_add(1));
        assert_eq!(doc.elem(fi).unwrap().value, "C:\\fakepath\\report.pdf");
        assert_eq!(doc.get_file_input(fi).len(), 1);
        assert_eq!(doc.get_file_input(fi)[0].name, "report.pdf");
        doc.set_file_input(fi, Vec::new());
        assert_eq!(doc.elem(fi).unwrap().value, "");
        assert!(doc.get_file_input(fi).is_empty());

        let img_pic = doc.get_element_by_id("img-pic").unwrap();
        let img_2x = doc.get_element_by_id("img-2x").unwrap();
        let img_w = doc.get_element_by_id("img-w").unwrap();
        let img_plain = doc.get_element_by_id("img-plain").unwrap();
        assert_eq!(
            doc.effective_img_src_with_density(img_pic, 2.0),
            Some(("pic2.webp".into(), 2.0))
        );
        assert_eq!(
            doc.effective_img_src_with_density(img_2x, 1.0),
            Some(("hi.png".into(), 2.0))
        );
        assert_eq!(
            doc.effective_img_src_with_density(img_w, 2.0),
            Some(("b.jpg".into(), 1.0))
        );
        assert_eq!(
            doc.effective_img_src_with_density(img_plain, 2.0),
            Some(("plain.png".into(), 1.0))
        );
    }

    #[test]
    fn pass4_wave1b_template_content_form_entries_and_styled_svg() {
        let mut doc = html::parse_html(
            r##"<html><body>
                <template id="tmpl"><div class="card"><span>Hello</span></div></template>
                <form id="f">
                    <input name="title" value="doc">
                    <input id="up" type="file" name="attachments">
                    <input id="empty-up" type="file" name="optional">
                    <button id="sub" name="act" value="send">Send</button>
                </form>
                <svg style="display:none">
                    <symbol id="icon-star" viewBox="0 0 24 24">
                        <path fill="currentColor" d="M12 2l3 7h7l-5 4 2 7-7-4-7 4 2-7-5-4h7z"/>
                    </symbol>
                </svg>
                <div id="dark-wrap" style="color:#f8fafc; fill:currentColor;">
                    <svg id="svg-css" viewBox="0 0 16 16"><path d="M0 0h16v16z" style="stroke: currentColor"/></svg>
                    <svg id="svg-use" viewBox="0 0 24 24"><use href="#icon-star"/></svg>
                </div>
            </body></html>"##,
        );

        let tmpl = doc.get_element_by_id("tmpl").unwrap();
        assert!(!doc.children_of(tmpl).is_empty());
        let frag = doc.template_content_id(tmpl);
        assert!(matches!(doc.nodes[frag.0].kind, NodeKind::Fragment));
        assert!(doc.children_of(tmpl).is_empty());
        assert_eq!(doc.children_of(frag).len(), 1);
        assert_eq!(doc.template_content_id(tmpl), frag);
        assert_eq!(doc.text_content(frag), "Hello");

        let form = doc.get_element_by_id("f").unwrap();
        let up = doc.get_element_by_id("up").unwrap();
        let sub = doc.get_element_by_id("sub").unwrap();
        let sf1 = SelectedFile { name: "a.txt".into(), mime: "text/plain".into(), bytes: b"abc".to_vec() };
        let sf2 = SelectedFile { name: "b.png".into(), mime: "image/png".into(), bytes: vec![1, 2] };
        doc.set_file_input(up, vec![sf1.clone(), sf2.clone()]);
        let entries = doc.collect_form_entries(form, Some(sub));
        assert_eq!(
            entries,
            vec![
                ("title".into(), FormFieldValue::Text("doc".into())),
                ("attachments".into(), FormFieldValue::File(sf1)),
                ("attachments".into(), FormFieldValue::File(sf2)),
                ("act".into(), FormFieldValue::Text("send".into())),
            ]
        );

        let styles = crate::web::css::compute_styles(&doc, &[], true, 800.0, 600.0, None, None);
        let svg_css = doc.get_element_by_id("svg-css").unwrap();
        let xml_css = doc.serialize_svg_xml_styled(svg_css, &styles);
        assert!(xml_css.contains("fill=\"#f8fafc\""), "got: {xml_css}");
        assert!(xml_css.contains("style=\"stroke: #f8fafc\""), "got: {xml_css}");

        let svg_use = doc.get_element_by_id("svg-use").unwrap();
        let xml_use = doc.serialize_svg_xml_styled(svg_use, &styles);
        assert!(xml_use.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""), "got: {xml_use}");
        assert!(xml_use.contains("<defs>") && xml_use.contains("id=\"icon-star\"") && xml_use.contains("viewBox=\"0 0 24 24\""), "got: {xml_use}");
        assert!(xml_use.contains("fill=\"#f8fafc\""), "got: {xml_use}");
        assert!(xml_use.contains("href=\"#icon-star\""), "got: {xml_use}");
        assert!(xml_use.contains("xlink:href=\"#icon-star\""), "got: {xml_use}");
    }

    #[test]
    fn pass5_wave1b_template_clone_svg_symbol_ancestor_and_depth_guards() {
        let mut doc = html::parse_html(
            r##"<html><body>
                <div id="host"><template id="t"><span class="item">One</span></template></div>
                <svg id="direct-sym" viewBox="0 0 16 16">
                    <symbol id="sym-a" viewBox="0 0 16 16"><rect width="16" height="16"/></symbol>
                    <defs><symbol id="sym-b" viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></symbol></defs>
                    <use href="#sym-a"/>
                </svg>
                <div id="app">
                    <p>Page Body</p>
                    <svg id="anc-use" viewBox="0 0 16 16"><use href="#app"/></svg>
                </div>
            </body></html>"##,
        );

        let tmpl = doc.get_element_by_id("t").unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let src_frag = doc.template_content_id(tmpl);
        assert_eq!(doc.inner_html(tmpl), "<span class=\"item\">One</span>");
        assert_eq!(doc.outer_html(tmpl), "<template id=\"t\"><span class=\"item\">One</span></template>");
        assert_eq!(doc.inner_html(host), "<template id=\"t\"><span class=\"item\">One</span></template>");

        let cloned = doc.clone_node(tmpl, true);
        let dst_frag = doc.template_content_id(cloned);
        assert_ne!(src_frag, dst_frag);
        assert_eq!(doc.inner_html(cloned), "<span class=\"item\">One</span>");
        assert_eq!(doc.outer_html(cloned), "<template id=\"t\"><span class=\"item\">One</span></template>");
        let extra = doc.create_element("b", Vec::new());
        doc.append_child(dst_frag, extra);
        assert!(!doc.inner_html(tmpl).contains("<b>"));
        assert!(doc.inner_html(cloned).contains("<b></b>"));

        let styles = crate::web::css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let direct_sym = doc.get_element_by_id("direct-sym").unwrap();
        let xml_sym = doc.serialize_svg_xml_styled(direct_sym, &styles);
        assert!(
            xml_sym.contains("<defs><svg width=\"100%\" height=\"100%\" id=\"sym-a\""),
            "expected direct <symbol> wrapped in <defs>, got: {xml_sym}"
        );
        assert!(
            !xml_sym.contains("<defs><defs>"),
            "symbol already in <defs> must not double-wrap: {xml_sym}"
        );

        let anc_use = doc.get_element_by_id("anc-use").unwrap();
        let xml_anc = doc.serialize_svg_xml_styled(anc_use, &styles);
        assert!(!xml_anc.contains("Page Body"), "ancestor DOM leaked into defs: {xml_anc}");
        assert!(!xml_anc.contains("<defs>"), "ancestor use must be skipped: {xml_anc}");

        let mut deep_doc = Document::new();
        let mut cur = deep_doc.create_element("div", Vec::new());
        let root_div = cur;
        deep_doc.append_child(deep_doc.root, root_div);
        for _ in 0..320 {
            let next = deep_doc.create_element("div", Vec::new());
            deep_doc.append_child(cur, next);
            cur = next;
        }
        let deep_clone = deep_doc.clone_node(root_div, true);
        assert!(deep_doc.outer_html(deep_clone).starts_with("<div>"));
    }

    #[test]
    fn pass6_wave1b_nth_overflow_selector_depth_svg_depth_and_iter_text() {
        let doc = html::parse_html("<html><body><div id='p'><span id='s'>x</span></div></body></html>");
        let span = doc.get_element_by_id("s").unwrap();
        assert!(!doc.matches_selector(span, ":nth-child(-1n-2147483647)"));
        assert!(!doc.matches_selector(span, ":nth-child(-1n-2147483648)"));
        assert!(doc.matches_selector(span, ":nth-child(0n+1)"));

        let deep_is = format!("{}div{}", ":is(".repeat(500), ")".repeat(500));
        let p_div = doc.get_element_by_id("p").unwrap();
        assert!(!doc.matches_selector(p_div, &deep_is));

        let mut deep_doc = Document::new();
        let mut cur = deep_doc.create_element("div", Vec::new());
        let root_div = cur;
        deep_doc.append_child(deep_doc.root, root_div);
        for _ in 0..500 {
            let next = deep_doc.create_element("div", Vec::new());
            deep_doc.append_child(cur, next);
            cur = next;
        }
        let leaf_span = deep_doc.create_element("span", Vec::new());
        deep_doc.append_child(cur, leaf_span);
        let leaf_txt = deep_doc.create_text("deep-leaf");
        deep_doc.append_child(leaf_span, leaf_txt);

        let deep_chain = format!("{}span", "div>".repeat(500));
        assert!(!deep_doc.matches_selector(leaf_span, &deep_chain));
        assert_eq!(deep_doc.text_content(root_div), "deep-leaf");

        let mut svg_doc = Document::new();
        let svg_root = svg_doc.create_element("svg", vec![("viewBox".to_string(), "0 0 16 16".to_string())]);
        svg_doc.append_child(svg_doc.root, svg_root);
        let mut sg = svg_root;
        for _ in 0..500 {
            let g = svg_doc.create_element("g", Vec::new());
            svg_doc.append_child(sg, g);
            sg = g;
        }
        let rect = svg_doc.create_element("rect", vec![("width".to_string(), "4".to_string())]);
        svg_doc.append_child(sg, rect);
        let svg_styles = crate::web::css::compute_styles(&svg_doc, &[], false, 800.0, 600.0, None, None);
        let xml = svg_doc.serialize_svg_xml_styled(svg_root, &svg_styles);
        assert!(xml.starts_with("<svg ") && xml.ends_with("</svg>"));
    }

    #[test]
    fn wave1a_compile_selector_list_and_matches_compiled() {
        let doc = html::parse_html(
            r##"<html><body>
                <div id="root-box" class="card primary">
                    <span class="badge">Hi</span>
                    <input id="q" placeholder="Search">
                </div>
            </body></html>"##,
        );
        let box_el = doc.get_element_by_id("root-box").unwrap();
        let badge = doc.query_selector(doc.root, ".badge").unwrap();
        let inp = doc.get_element_by_id("q").unwrap();
        let state = MatchState::default();

        let compiled = compile_selector_list(
            "#root-box, div.card > span.badge, input::placeholder, span::before, span:after, input::-webkit-search-cancel-button, & .invalid, *",
        );
        assert_eq!(compiled.len(), 6);
        assert_eq!(compiled[0].key, SelectorKey::Id("root-box".into()));
        assert_eq!(compiled[0].pseudo_el, None);
        assert!(doc.matches_compiled(box_el, &compiled[0], &state));
        assert!(!doc.matches_compiled(badge, &compiled[0], &state));

        assert_eq!(compiled[1].key, SelectorKey::Class("badge".into()));
        assert_eq!(compiled[1].pseudo_el, None);
        assert!(doc.matches_compiled(badge, &compiled[1], &state));

        assert_eq!(compiled[2].key, SelectorKey::Tag("input".into()));
        assert_eq!(compiled[2].pseudo_el.as_deref(), Some("placeholder"));
        assert!(doc.matches_compiled(inp, &compiled[2], &state));

        assert_eq!(compiled[3].key, SelectorKey::Tag("span".into()));
        assert_eq!(compiled[3].pseudo_el.as_deref(), Some("before"));
        assert!(doc.matches_compiled(badge, &compiled[3], &state));

        assert_eq!(compiled[4].key, SelectorKey::Tag("span".into()));
        assert_eq!(compiled[4].pseudo_el.as_deref(), Some("after"));
        assert!(doc.matches_compiled(badge, &compiled[4], &state));

        assert_eq!(compiled[5].key, SelectorKey::Universal);
        assert_eq!(compiled[5].pseudo_el, None);
        assert!(doc.matches_compiled(box_el, &compiled[5], &state));

        let hover_sel = compile_selector_list("div:hover > span");
        assert_eq!(hover_sel.len(), 1);
        assert!(!doc.matches_compiled(badge, &hover_sel[0], &state));
        let hovered = MatchState { hovered: Some(badge), ..Default::default() };
        assert!(doc.matches_compiled(badge, &hover_sel[0], &hovered));

        let tw_before = compile_selector_list(r".md\:before");
        assert_eq!(tw_before.len(), 1);
        assert_eq!(tw_before[0].pseudo_el, None);
        assert_eq!(tw_before[0].key, SelectorKey::Class("md:before".into()));
    }

    #[test]
    fn wave1a_escaped_attr_values_and_invalid_selector_rejection() {
        let doc = html::parse_html(
            r##"<html><body>
                <div id="seg" data-component="SegmentedControl.Divider" data-q='a"b\c' class="a,b c(1)"></div>
            </body></html>"##,
        );
        let seg = doc.get_element_by_id("seg").unwrap();
        assert!(doc.matches_selector(seg, r"[data-component=SegmentedControl\.Divider]"));
        assert!(doc.matches_selector(seg, r#"[data-q="a\"b\\c"]"#));
        assert!(doc.matches_selector(seg, r".a\,b, .other"));
        assert!(doc.matches_selector(seg, r".c\(1\)"));
        assert!(doc.matches_selector(seg, r"div:not(.x\)y)"));

        assert!(compile_selector_list("& .foo").is_empty());
        assert!(compile_selector_list("svg|a").is_empty());
        assert!(compile_selector_list("@media screen").is_empty());
        assert!(compile_selector_list("div >").is_empty());
        assert!(compile_selector_list("> div").is_empty());
        assert!(compile_selector_list("div > > span").is_empty());
        assert!(!doc.matches_selector(seg, "& div"));
        assert!(!doc.matches_selector(seg, "div|span"));
    }

    #[test]
    fn wave1a_nth_child_of_selector_and_has_short_circuit() {
        let doc = html::parse_html(
            r##"<html><body>
                <ul id="list">
                    <li id="i1" class="item">1</li>
                    <li id="i2" class="sep">-</li>
                    <li id="i3" class="item">2</li>
                    <li id="i4" class="item">3</li>
                    <li id="i5" class="sep">-</li>
                    <li id="i6" class="item">4</li>
                </ul>
                <div id="outer"><section class="box"><span class="needle"></span></section></div>
            </body></html>"##,
        );
        let i1 = doc.get_element_by_id("i1").unwrap();
        let i2 = doc.get_element_by_id("i2").unwrap();
        let i3 = doc.get_element_by_id("i3").unwrap();
        let i4 = doc.get_element_by_id("i4").unwrap();
        let i6 = doc.get_element_by_id("i6").unwrap();
        assert!(!doc.matches_selector(i1, ":nth-child(2n of .item)"));
        assert!(!doc.matches_selector(i2, ":nth-child(2n of .item)"));
        assert!(doc.matches_selector(i3, ":nth-child(2n of .item)"));
        assert!(!doc.matches_selector(i4, ":nth-child(2n of .item)"));
        assert!(doc.matches_selector(i6, ":nth-child(2n of .item)"));
        assert!(doc.matches_selector(i6, ":nth-last-child(1 of .item)"));
        assert!(doc.matches_selector(i4, ":nth-last-child(2 of .item)"));
        assert!(!doc.matches_selector(i2, ":nth-last-child(1 of .item)"));
        assert!(doc.matches_selector(i4, "li:nth-last-of-type(3)"));

        let sec = doc.query_selector(doc.root, "section.box").unwrap();
        assert!(doc.matches_selector(sec, "#outer > section.box:has(> .needle)"));
        assert!(!doc.matches_selector(sec, "#missing > section.box:has(> .needle)"));
    }

    #[test]
    fn wave1a_modern_pseudo_classes() {
        let mut doc = html::parse_html(
            r##"<html lang="en-US"><body>
                <input id="empty-ph" placeholder="Type here">
                <input id="filled-ph" placeholder="Type here" value="hello">
                <textarea id="ta-empty" placeholder="Notes"></textarea>
                <input id="ro" readonly>
                <input id="req-empty" required>
                <input id="req-ok" required value="ok">
                <input id="bad-mail" type="email" value="nope">
                <input id="good-mail" type="email" value="a@b.com">
                <progress id="prog-ind"></progress>
                <progress id="prog-det" value="50" max="100"></progress>
                <details id="det-open" open><summary>S</summary></details>
                <details id="det-closed"><summary>S</summary></details>
                <dialog id="dlg-open" open></dialog>
                <div id="pop" popover></div>
                <div id="ce" contenteditable="true"><span id="ce-child">x</span></div>
                <div id="rtl-wrap" dir="rtl"><span id="rtl-inner">hi</span><b id="ltr-inner" dir="ltr">ok</b></div>
                <div id="fr-wrap" lang="fr-CA"><em id="fr-inner">bonjour</em></div>
                <custom-card id="cc"></custom-card>
                <div id="host-el" class="active"></div>
            </body></html>"##,
        );
        let empty_ph = doc.get_element_by_id("empty-ph").unwrap();
        let filled_ph = doc.get_element_by_id("filled-ph").unwrap();
        let ta_empty = doc.get_element_by_id("ta-empty").unwrap();
        let ro = doc.get_element_by_id("ro").unwrap();
        let req_empty = doc.get_element_by_id("req-empty").unwrap();
        let req_ok = doc.get_element_by_id("req-ok").unwrap();
        let bad_mail = doc.get_element_by_id("bad-mail").unwrap();
        let good_mail = doc.get_element_by_id("good-mail").unwrap();
        let prog_ind = doc.get_element_by_id("prog-ind").unwrap();
        let prog_det = doc.get_element_by_id("prog-det").unwrap();
        let det_open = doc.get_element_by_id("det-open").unwrap();
        let det_closed = doc.get_element_by_id("det-closed").unwrap();
        let dlg_open = doc.get_element_by_id("dlg-open").unwrap();
        let pop = doc.get_element_by_id("pop").unwrap();
        let ce_child = doc.get_element_by_id("ce-child").unwrap();
        let rtl_inner = doc.get_element_by_id("rtl-inner").unwrap();
        let ltr_inner = doc.get_element_by_id("ltr-inner").unwrap();
        let fr_inner = doc.get_element_by_id("fr-inner").unwrap();
        let cc = doc.get_element_by_id("cc").unwrap();
        let host_el = doc.get_element_by_id("host-el").unwrap();

        assert!(doc.matches_selector(empty_ph, ":placeholder-shown"));
        assert!(!doc.matches_selector(filled_ph, ":placeholder-shown"));
        assert!(doc.matches_selector(ta_empty, ":placeholder-shown"));

        assert!(doc.matches_selector(empty_ph, ":read-write"));
        assert!(!doc.matches_selector(empty_ph, ":read-only"));
        assert!(doc.matches_selector(ro, ":read-only"));
        assert!(doc.matches_selector(ce_child, ":read-write"));

        assert!(doc.matches_selector(req_empty, ":required:invalid"));
        assert!(doc.matches_selector(req_ok, ":required:valid"));
        assert!(doc.matches_selector(empty_ph, ":optional:valid"));
        assert!(doc.matches_selector(bad_mail, ":invalid"));
        assert!(doc.matches_selector(good_mail, ":valid"));
        assert!(doc.matches_selector(prog_ind, ":indeterminate"));
        assert!(!doc.matches_selector(prog_det, ":indeterminate"));

        assert!(doc.matches_selector(det_open, ":open"));
        assert!(!doc.matches_selector(det_closed, ":open"));
        assert!(doc.matches_selector(dlg_open, ":open"));
        assert!(!doc.matches_selector(dlg_open, ":modal"));
        assert!(!doc.matches_selector(pop, ":popover-open"));
        assert!(!doc.matches_selector(pop, ":target"));
        assert!(!doc.matches_selector(pop, ":visited"));

        assert!(doc.matches_selector(pop, ":defined"));
        assert!(!doc.matches_selector(cc, ":defined"));

        assert!(doc.matches_selector(empty_ph, ":dir(ltr)"));
        assert!(!doc.matches_selector(empty_ph, ":dir(rtl)"));
        assert!(doc.matches_selector(rtl_inner, ":dir(rtl)"));
        assert!(doc.matches_selector(ltr_inner, ":dir(ltr)"));

        assert!(doc.matches_selector(empty_ph, ":lang(en)"));
        assert!(doc.matches_selector(empty_ph, ":lang(en-us)"));
        assert!(!doc.matches_selector(empty_ph, ":lang(fr)"));
        assert!(doc.matches_selector(fr_inner, ":lang(fr)"));
        assert!(!doc.matches_selector(fr_inner, ":lang(en)"));

        assert!(!doc.matches_selector(host_el, ":host"));
        doc.attach_shadow(host_el, true).unwrap();
        assert!(doc.matches_selector(host_el, ":host"));
        assert!(doc.matches_selector(host_el, ":host(.active)"));
        assert!(!doc.matches_selector(host_el, ":host(.inactive)"));
    }

    #[test]
    fn wave1a_stylesheet_urls_dedup_and_filtering() {
        let doc = html::parse_html(
            r##"<html><head>
                <link rel="stylesheet" href="/a.css">
                <link rel="stylesheet" href="/a.css">
                <link rel="stylesheet" href="/disabled.css" disabled>
                <link rel="alternate stylesheet" href="/alt.css">
                <link rel="stylesheet" href="/print.css" media="print">
                <link rel="stylesheet" href="/speech.css" media="  SPEECH  ">
                <link rel="stylesheet" href="/braille.css" media="braille">
                <link rel="stylesheet" href="/screen.css" media="screen">
                <link rel="stylesheet" href="/all.css" media="all">
                <link rel="stylesheet" href="/mq.css" media="only screen and (min-width: 768px)">
                <link rel="stylesheet" href="/dark.css" media="(prefers-color-scheme: dark)">
                <link rel="stylesheet" href="/a.css">
            </head><body></body></html>"##,
        );
        let base = ParsedUrl::parse("https://example.com/page").unwrap();
        assert_eq!(
            doc.stylesheet_urls(&base),
            vec![
                "https://example.com/a.css",
                "https://example.com/screen.css",
                "https://example.com/all.css",
                "https://example.com/mq.css",
                "https://example.com/dark.css",
            ]
        );
    }

    #[test]
    fn dom_gen2_atoms_dirty_bits_and_free_list() {
        let mut doc = Document::new();
        assert!(doc.full_restyle_needed);
        assert_eq!(doc.atoms.as_str(AtomId::NONE), "");
        assert_eq!(doc.atoms.intern(""), AtomId::NONE);

        let div = doc.create_element(
            "DIV",
            vec![
                ("id".into(), "hero".into()),
                ("class".into(), "card primary".into()),
                ("data-role".into(), "banner".into()),
            ],
        );
        let div_atom = doc.atoms.get("div").unwrap();
        assert_eq!(doc.atoms.intern_ascii_lower("Div"), div_atom);
        assert_eq!(doc.atoms.as_str(div_atom), "div");
        let hero_atom = doc.atoms.get("hero").unwrap();
        let card_atom = doc.atoms.get("card").unwrap();
        let primary_atom = doc.atoms.get("primary").unwrap();
        {
            let e = doc.elem(div).unwrap();
            assert_eq!(e.tag_atom, div_atom);
            assert_eq!(e.id_atom, Some(hero_atom));
            assert_eq!(e.class_atoms, vec![card_atom, primary_atom]);
            let expected_bloom = bloom_hash_feature(b'T', "div")
                | bloom_hash_feature(b'#', "hero")
                | bloom_hash_feature(b'.', "card")
                | bloom_hash_feature(b'.', "primary")
                | bloom_hash_feature(b'[', "id")
                | bloom_hash_feature(b'[', "class")
                | bloom_hash_feature(b'[', "data-role");
            assert_eq!(e.elem_bloom, expected_bloom);
        }
        assert_eq!(
            doc.nodes[div.0].dirty,
            DIRTY_STYLE | DIRTY_LAYOUT | DIRTY_PAINT
        );

        let child = doc.create_element_ns(Some("http://www.w3.org/2000/svg"), "SVG");
        assert_eq!(
            doc.elem(child).unwrap().tag_atom,
            doc.atoms.get("svg").unwrap()
        );
        let leaf = doc.create_element("span", Vec::new());
        let txt = doc.create_text("");
        doc.append_child(doc.root, div);
        doc.append_child(div, child);
        doc.append_child(child, leaf);
        doc.append_child(leaf, txt);

        let sr = doc.attach_shadow(div, true).unwrap();
        let sh_inner = doc.create_element("b", Vec::new());
        doc.append_child(sr, sh_inner);

        doc.clear_style_dirty_all();
        doc.clear_layout_dirty_all();
        assert!(!doc.full_restyle_needed);
        assert!(doc.pending_style_invals.is_empty());
        assert_eq!(
            doc.nodes[doc.root.0].dirty
                & (DIRTY_STYLE | DIRTY_CHILD_STYLE | DIRTY_LAYOUT | DIRTY_CHILD_LAYOUT),
            0
        );

        doc.add_class(leaf, "active");
        assert_eq!(
            doc.pending_style_invals,
            vec![StyleInval::Class(leaf, "active".into())]
        );
        assert!(doc
            .elem(leaf)
            .unwrap()
            .class_atoms
            .contains(&doc.atoms.get("active").unwrap()));
        assert_ne!(
            doc.elem(leaf).unwrap().elem_bloom & bloom_hash_feature(b'.', "active"),
            0
        );
        assert_ne!(doc.nodes[leaf.0].dirty & (DIRTY_STYLE | DIRTY_PAINT), 0);
        assert_ne!(doc.nodes[child.0].dirty & DIRTY_CHILD_STYLE, 0);
        assert_ne!(doc.nodes[div.0].dirty & DIRTY_CHILD_STYLE, 0);
        assert_ne!(doc.nodes[doc.root.0].dirty & DIRTY_CHILD_STYLE, 0);

        doc.clear_style_dirty_all();
        doc.remove_class(leaf, "active");
        assert_eq!(
            doc.pending_style_invals,
            vec![StyleInval::Class(leaf, "active".into())]
        );
        assert!(doc.elem(leaf).unwrap().class_atoms.is_empty());

        doc.clear_style_dirty_all();
        doc.set_attr(div, "class", "card accent");
        assert_eq!(
            doc.pending_style_invals,
            vec![
                StyleInval::Class(div, "primary".into()),
                StyleInval::Class(div, "accent".into()),
            ]
        );

        doc.clear_style_dirty_all();
        doc.set_attr(div, "id", "next-hero");
        assert_eq!(
            doc.pending_style_invals,
            vec![
                StyleInval::Id(div, "hero".into()),
                StyleInval::Id(div, "next-hero".into()),
            ]
        );
        assert_eq!(doc.elem(div).unwrap().id_atom, doc.atoms.get("next-hero"));

        doc.clear_style_dirty_all();
        doc.set_attr(leaf, "style", "color: red");
        assert_eq!(doc.pending_style_invals, vec![StyleInval::SelfOnly(leaf)]);

        doc.clear_style_dirty_all();
        doc.clear_layout_dirty_all();
        doc.set_text_data(txt, "non-empty");
        assert_eq!(doc.pending_style_invals, vec![StyleInval::SelfOnly(leaf)]);
        assert_ne!(doc.nodes[txt.0].dirty & DIRTY_LAYOUT, 0);
        assert_ne!(doc.nodes[leaf.0].dirty & (DIRTY_STYLE | DIRTY_CHILD_LAYOUT), 0);

        doc.clear_style_dirty_all();
        doc.mark_style_dirty(sh_inner);
        assert_ne!(doc.nodes[sr.0].dirty & DIRTY_CHILD_STYLE, 0);
        assert_ne!(doc.nodes[div.0].dirty & DIRTY_CHILD_STYLE, 0);
        assert_ne!(doc.nodes[doc.root.0].dirty & DIRTY_CHILD_STYLE, 0);

        doc.clear_style_dirty_all();
        doc.clear_layout_dirty_all();
        doc.mark_layout_dirty(sh_inner);
        assert_ne!(doc.nodes[sh_inner.0].dirty & DIRTY_LAYOUT, 0);
        assert_ne!(doc.nodes[sr.0].dirty & DIRTY_CHILD_LAYOUT, 0);
        assert_ne!(doc.nodes[div.0].dirty & DIRTY_CHILD_LAYOUT, 0);
        assert_ne!(doc.nodes[doc.root.0].dirty & DIRTY_CHILD_LAYOUT, 0);

        doc.clear_style_dirty_all();
        for i in 0..257 {
            doc.record_style_inval(StyleInval::Class(leaf, format!("c{i}")));
        }
        assert!(doc.full_restyle_needed);
        assert!(doc.pending_style_invals.is_empty());

        let attached_recycled = doc.recycle_detached_subtree(child);
        assert_eq!(attached_recycled, 0);
        assert_eq!(doc.recycle_detached_subtree(doc.root), 0);

        doc.remove_node(child);
        assert!(doc.free_list.is_empty());
        assert_eq!(doc.parent_of(leaf), Some(child));
        doc.append_child(div, child);
        assert_eq!(doc.parent_of(child), Some(div));

        doc.remove_node(child);
        let g_child_before = doc.node_generation(child);
        let g_leaf_before = doc.node_generation(leaf);
        let nodes_before = doc.nodes.len();
        let recycled = doc.recycle_detached_subtree(child);
        assert_eq!(recycled, 3);
        assert_eq!(doc.node_generation(child), g_child_before + 1);
        assert_eq!(doc.node_generation(leaf), g_leaf_before + 1);
        assert_eq!(doc.free_list.len(), 3);
        assert_eq!(doc.recycle_detached_subtree(child), 0);

        let reused = doc.create_element("p", vec![("class".into(), "fresh".into())]);
        assert_eq!(doc.nodes.len(), nodes_before);
        assert!(reused == child || reused == leaf || reused == txt);
        assert_eq!(doc.node_generation(reused), 1);
        assert_eq!(doc.elem(reused).unwrap().tag, "p");
        assert_eq!(
            doc.elem(reused).unwrap().tag_atom,
            doc.atoms.get("p").unwrap()
        );
        assert_eq!(
            doc.nodes[reused.0].dirty,
            DIRTY_STYLE | DIRTY_LAYOUT | DIRTY_PAINT
        );
    }

    #[test]
    fn compiled_selector_ancestor_bloom_and_flags() {
        let doc = html::parse_html(
            r##"<html><body>
                <section id="wrap" class="outer" data-k="1">
                    <div class="a">
                        <span class="b"></span>
                        <em id="target1" class="c"></em>
                    </div>
                </section>
                <main>
                    <div class="uncle"></div>
                    <section class="parent">
                        <em id="target2" class="leaf"></em>
                    </section>
                </main>
            </body></html>"##,
        );
        let state = MatchState::default();
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let t1 = doc.get_element_by_id("target1").unwrap();
        let t2 = doc.get_element_by_id("target2").unwrap();

        let anc_bloom_of = |mut id: NodeId| -> u64 {
            let mut bits = 0u64;
            while let Some(p) = doc.parent_of(id) {
                if let Some(e) = doc.elem(p) {
                    bits |= e.elem_bloom;
                }
                id = p;
            }
            bits
        };

        let s_ab_plus_c = &compile_selector_list("div.a > span.b + em.c")[0];
        let exp_a = bloom_hash_feature(b'T', "div") | bloom_hash_feature(b'.', "a");
        assert_eq!(s_ab_plus_c.ancestor_bloom, exp_a);
        assert_eq!(s_ab_plus_c.sel_flags, SEL_FLAG_SIBLING);
        assert!(doc.matches_compiled_with_bloom(t1, s_ab_plus_c, &state, anc_bloom_of(t1)));
        assert!(!doc.matches_compiled_with_bloom(t1, s_ab_plus_c, &state, 0));

        let s_desc = &compile_selector_list("section#wrap[data-k] em.c")[0];
        let exp_wrap = bloom_hash_feature(b'T', "section")
            | bloom_hash_feature(b'#', "wrap")
            | bloom_hash_feature(b'[', "data-k");
        assert_eq!(s_desc.ancestor_bloom, exp_wrap);
        assert_eq!(s_desc.sel_flags, 0);
        assert!(doc.matches_compiled_with_bloom(t1, s_desc, &state, anc_bloom_of(t1)));
        assert!(!doc.matches_compiled_with_bloom(t1, s_desc, &state, anc_bloom_of(wrap)));

        let s_uncle = &compile_selector_list("div.uncle + section.parent > em.leaf")[0];
        let exp_parent = bloom_hash_feature(b'T', "section") | bloom_hash_feature(b'.', "parent");
        assert_eq!(s_uncle.ancestor_bloom, exp_parent);
        assert_eq!(s_uncle.sel_flags, SEL_FLAG_SIBLING);
        let t2_anc = anc_bloom_of(t2);
        assert!(doc.matches_compiled_with_bloom(t2, s_uncle, &state, t2_anc));
        assert!(!doc.matches_compiled_with_bloom(t2, s_uncle, &state, 0));

        assert_eq!(
            compile_selector_list("li:nth-child(2n+1)")[0].sel_flags,
            SEL_FLAG_POSITIONAL
        );
        assert_eq!(
            compile_selector_list("li:first-child")[0].sel_flags,
            SEL_FLAG_POSITIONAL
        );
        assert_eq!(
            compile_selector_list("section:has(> .needle)")[0].sel_flags,
            SEL_FLAG_HAS
        );
        assert_eq!(
            compile_selector_list("div:empty")[0].sel_flags,
            SEL_FLAG_EMPTY
        );
        assert_eq!(
            compile_selector_list("a:hover")[0].sel_flags,
            SEL_FLAG_STATE
        );
        assert_eq!(
            compile_selector_list("input:focus-visible")[0].sel_flags,
            SEL_FLAG_STATE
        );
        assert_eq!(
            compile_selector_list("div:focus-within")[0].sel_flags,
            SEL_FLAG_STATE
        );
        assert_eq!(
            compile_selector_list(":host(.active)")[0].sel_flags,
            SEL_FLAG_HOST
        );
        assert_eq!(
            compile_selector_list(":host-context(.dark)")[0].sel_flags,
            SEL_FLAG_HOST
        );
        assert_eq!(
            compile_selector_list("li:first-child + li:hover:has(> span):empty")[0].sel_flags,
            SEL_FLAG_SIBLING | SEL_FLAG_POSITIONAL | SEL_FLAG_STATE | SEL_FLAG_HAS | SEL_FLAG_EMPTY
        );
    }

    #[test]
    fn shadow_dom_v1_slots_host_context_slotted_and_part() {
        let mut doc = html::parse_html(
            r##"<html><body class="theme dark">
                <div id="host" class="box">
                    <h2 id="title" slot="header">Title</h2>
                    <p id="body-p">Body</p>
                    <span id="orphan" slot="missing">Ghost</span>
                </div>
                <div id="plain"></div>
            </body></html>"##,
        );
        let host = doc.get_element_by_id("host").unwrap();
        let plain = doc.get_element_by_id("plain").unwrap();
        let title = doc.get_element_by_id("title").unwrap();
        let body_p = doc.get_element_by_id("body-p").unwrap();
        let orphan = doc.get_element_by_id("orphan").unwrap();
        let text_child = doc.create_text("loose");
        doc.append_child(host, text_child);

        let sr = doc.attach_shadow(host, true).unwrap();
        let slot_hdr = doc.create_element("slot", vec![("name".into(), "header".into())]);
        let slot_hdr_dup = doc.create_element("slot", vec![("name".into(), "header".into())]);
        let slot_def = doc.create_element("slot", Vec::new());
        let slot_fb = doc.create_element("slot", vec![("name".into(), "footer".into())]);
        let fb_span = doc.create_element("span", Vec::new());
        doc.append_child(slot_fb, fb_span);
        let part_btn = doc.create_element("button", vec![("part".into(), "btn primary".into())]);
        doc.append_child(sr, slot_hdr);
        doc.append_child(sr, slot_hdr_dup);
        doc.append_child(sr, slot_def);
        doc.append_child(sr, slot_fb);
        doc.append_child(sr, part_btn);

        assert_eq!(doc.assigned_slot(title), Some(slot_hdr));
        assert_eq!(doc.assigned_slot(body_p), Some(slot_def));
        assert_eq!(doc.assigned_slot(text_child), Some(slot_def));
        assert_eq!(doc.assigned_slot(orphan), None);

        assert_eq!(doc.assigned_nodes(slot_hdr, false), vec![title]);
        assert_eq!(doc.assigned_nodes(slot_hdr_dup, false), Vec::<NodeId>::new());
        let def_nodes = doc.assigned_nodes(slot_def, false);
        assert!(def_nodes.contains(&body_p));
        assert!(def_nodes.contains(&text_child));
        assert_eq!(doc.assigned_elements(slot_def, false), vec![body_p]);

        assert_eq!(doc.assigned_nodes(slot_fb, false), Vec::<NodeId>::new());
        assert_eq!(doc.assigned_nodes(slot_fb, true), vec![fb_span]);
        assert_eq!(doc.assigned_elements(slot_fb, true), vec![fb_span]);

        let inner_host = doc.create_element("inner-card", Vec::new());
        let outer_slot = doc.create_element("slot", vec![("name".into(), "nested".into())]);
        let nested_item = doc.create_element("em", vec![("slot".into(), "nested".into())]);
        doc.append_child(host, nested_item);
        doc.append_child(inner_host, outer_slot);
        doc.append_child(sr, inner_host);
        let inner_sr = doc.attach_shadow(inner_host, true).unwrap();
        let inner_slot = doc.create_element("slot", Vec::new());
        doc.append_child(inner_sr, inner_slot);
        assert_eq!(doc.assigned_nodes(inner_slot, false), vec![outer_slot]);
        assert_eq!(doc.assigned_nodes(inner_slot, true), vec![nested_item]);
        assert_eq!(doc.assigned_elements(inner_slot, true), vec![nested_item]);

        assert!(doc.matches_selector(host, ":host-context(.dark)"));
        assert!(doc.matches_selector(host, ":host-context(body.theme)"));
        assert!(doc.matches_selector(host, ":host-context(.box)"));
        assert!(!doc.matches_selector(host, ":host-context(.light)"));
        assert!(!doc.matches_selector(plain, ":host-context(.dark)"));

        let slotted = compile_selector_list(
            "::slotted(.item), slot::slotted(span.lbl), my-card::part(btn primary), span::before",
        );
        assert_eq!(slotted.len(), 4);
        assert_eq!(slotted[0].pseudo_el.as_deref(), Some("slotted"));
        assert_eq!(slotted[0].pseudo_arg.as_deref(), Some(".item"));
        assert_eq!(slotted[1].pseudo_el.as_deref(), Some("slotted"));
        assert_eq!(slotted[1].pseudo_arg.as_deref(), Some("span.lbl"));
        assert_eq!(slotted[2].pseudo_el.as_deref(), Some("part"));
        assert_eq!(slotted[2].pseudo_arg.as_deref(), Some("btn primary"));
        assert_eq!(slotted[3].pseudo_el.as_deref(), Some("before"));
        assert_eq!(slotted[3].pseudo_arg, None);

        assert!(doc.matches_part(part_btn, "btn"));
        assert!(doc.matches_part(part_btn, "primary btn"));
        assert!(!doc.matches_part(part_btn, "btn secondary"));
        assert!(!doc.matches_part(part_btn, "BTN"));
        assert!(!doc.matches_part(part_btn, "   "));
        assert!(!doc.matches_part(plain, "btn"));
    }

    #[test]
    fn phase8_svg_attr_dirty_clone_case_and_d2d_rgba_split() {
        let mut doc = html::parse_html(
            r##"<html><body>
                <div id="wrap">
                    <svg id="icon" viewBox="0 0 24 24">
                        <path id="p" d="M0 0h10v10z" fill="#111111"/>
                    </svg>
                </div>
                <div id="html-box"></div>
            </body></html>"##,
        );
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let icon = doc.get_element_by_id("icon").unwrap();
        let p = doc.get_element_by_id("p").unwrap();
        let html_box = doc.get_element_by_id("html-box").unwrap();

        let clear_all = |d: &mut Document| {
            d.clear_style_dirty_all();
            d.clear_layout_dirty_all();
            for n in &mut d.nodes {
                n.dirty &= !DIRTY_PAINT;
            }
        };

        clear_all(&mut doc);
        doc.set_attr(p, "d", "M0 0h20v20z");
        assert_ne!(doc.nodes[icon.0].dirty & DIRTY_LAYOUT, 0);
        assert_ne!(doc.nodes[icon.0].dirty & DIRTY_PAINT, 0);
        assert_ne!(doc.nodes[wrap.0].dirty & DIRTY_CHILD_LAYOUT, 0);

        clear_all(&mut doc);
        doc.remove_attr(p, "fill");
        assert_ne!(doc.nodes[icon.0].dirty & DIRTY_LAYOUT, 0);
        assert_ne!(doc.nodes[icon.0].dirty & DIRTY_PAINT, 0);

        clear_all(&mut doc);
        doc.set_attr(icon, "viewBox", "0 0 48 48");
        assert_ne!(doc.nodes[icon.0].dirty & DIRTY_LAYOUT, 0);
        assert_ne!(doc.nodes[icon.0].dirty & DIRTY_PAINT, 0);

        clear_all(&mut doc);
        doc.set_attr(html_box, "data-x", "1");
        assert_eq!(doc.nodes[html_box.0].dirty & DIRTY_LAYOUT, 0);

        let mut foreign = Document::new();
        let svg_root = foreign.create_element_ns(Some(html::SVG_NS), "svg");
        let lg = foreign.create_element_ns(Some(html::SVG_NS), "linearGradient");
        let cp = foreign.create_element_ns(Some(html::SVG_NS), "clipPath");
        let fo = foreign.create_element_ns(Some(html::SVG_NS), "foreignObject");
        let blur = foreign.create_element_ns(Some(html::SVG_NS), "feGaussianBlur");
        foreign.append_child(svg_root, lg);
        foreign.append_child(svg_root, cp);
        foreign.append_child(svg_root, fo);
        foreign.append_child(svg_root, blur);
        let cloned_svg = foreign.clone_node(svg_root, true);
        let kids = foreign.element_children_of(cloned_svg);
        let cloned_tags: Vec<&str> = kids
            .iter()
            .map(|&nid| foreign.elem(nid).unwrap().tag.as_str())
            .collect();
        assert_eq!(
            cloned_tags,
            vec!["linearGradient", "clipPath", "foreignObject", "feGaussianBlur"]
        );
        for &nid in &kids {
            assert_eq!(foreign.elem(nid).unwrap().ns.as_deref(), Some(html::SVG_NS));
        }
        let math_root = foreign.create_element_ns(Some(html::MATHML_NS), "math");
        let ann_xml = foreign.create_element_ns(Some(html::MATHML_NS), "annotation-xml");
        foreign.append_child(math_root, ann_xml);
        let cloned_math = foreign.clone_node(math_root, true);
        let cloned_ann = foreign.element_children_of(cloned_math)[0];
        assert_eq!(foreign.elem(cloned_ann).unwrap().tag, "annotation-xml");
        assert_eq!(foreign.elem(cloned_ann).unwrap().ns.as_deref(), Some(html::MATHML_NS));

        let d2d_doc = html::parse_html(
            r##"<html><body>
                <svg id="s" viewBox="0 0 24 24">
                    <g id="hidden-disp" style="display:none"><path d="M1 1h5v5z"/></g>
                    <g id="hidden-vis" style="visibility:hidden"><path d="M2 2h5v5z"/></g>
                    <path id="inline-rgba" d="M0 0h10v10z" fill="rgba(255, 0, 0, 0.5)" stroke="rgba(0, 128, 255, 0.25)"/>
                    <path id="css-rgba" class="semi" d="M0 0h8v8z"/>
                </svg>
            </body></html>"##,
        );
        let sheet = crate::web::css::parse_css(
            ".semi { fill: rgba(0, 255, 0, 0.5); stroke: rgba(0, 0, 255, 0.25); opacity: 0.6; }",
        );
        let styles = crate::web::css::compute_styles(&d2d_doc, &[sheet], false, 800.0, 600.0, None, None);
        let s = d2d_doc.get_element_by_id("s").unwrap();
        let xml = d2d_doc.serialize_svg_xml_styled(s, &styles);
        assert!(!xml.contains("hidden-disp") && !xml.contains("M1 1h5v5z"), "got: {xml}");
        assert!(!xml.contains("hidden-vis") && !xml.contains("M2 2h5v5z"), "got: {xml}");
        assert!(!xml.contains("rgba("), "Direct2D must never receive rgba(): {xml}");
        assert!(xml.contains("fill=\"#ff0000\"") && xml.contains("fill-opacity=\"0.502\""), "got: {xml}");
        assert!(xml.contains("stroke=\"#0080ff\"") && xml.contains("stroke-opacity=\"0.251\""), "got: {xml}");
        assert!(xml.contains("fill=\"#00ff00\"") && xml.contains("stroke=\"#0000ff\""), "got: {xml}");
        assert!(xml.contains("opacity=\"0.600\""), "got: {xml}");

        let compiled = compile_selector_list_with_raw("div.a, #b > span");
        assert_eq!(compiled.len(), 2);
        assert_eq!(compiled[0].0, "div.a");
        assert_eq!(compiled[1].0, "#b > span");
    }

    #[test]
    fn phase9_svg_attr_dedup_xlink_xml_clean_and_shadow_use() {
        let mut doc = html::parse_html("<html><body><div id=\"host\"></div></body></html>");
        let svg_dedup = doc.create_element(
            "svg",
            vec![
                ("viewBox".into(), "0 0 24 24".into()),
                ("style".into(), "pointer-events: none; display: inherit; width: 100%; height: 100%;".into()),
                ("inkscape:label".into(), "layer1".into()),
                ("123bad".into(), "x".into()),
            ],
        );
        doc.set_attr(svg_dedup, "viewBox", "0 0 32 32");
        assert_eq!(
            doc.elem(svg_dedup)
                .unwrap()
                .attrs
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("viewbox"))
                .count(),
            1
        );
        let img_child = doc.create_element("image", vec![("xlink:href".into(), "pic.png".into())]);
        doc.append_child(svg_dedup, img_child);
        let host = doc.get_element_by_id("host").unwrap();
        doc.append_child(host, svg_dedup);

        let styles = crate::web::css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let xml_dedup = doc.serialize_svg_xml_styled(svg_dedup, &styles);
        assert_eq!(xml_dedup.matches("viewBox=").count(), 1, "got: {xml_dedup}");
        assert!(xml_dedup.contains("viewBox=\"0 0 32 32\""), "got: {xml_dedup}");
        assert!(xml_dedup.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""), "got: {xml_dedup}");
        assert!(!xml_dedup.contains("pointer-events"), "got: {xml_dedup}");
        assert!(!xml_dedup.contains("style="), "empty stripped root style should be omitted: {xml_dedup}");
        assert!(!xml_dedup.contains("inkscape:label"), "undeclared ns must be skipped: {xml_dedup}");
        assert!(!xml_dedup.contains("123bad"), "invalid XML attr must be skipped: {xml_dedup}");

        doc.remove_attr(svg_dedup, "viewbox");
        assert!(doc.elem(svg_dedup).unwrap().get_attr("viewBox").is_none());

        let sr = doc.attach_shadow(host, true).unwrap();
        let sr_style = doc.create_element("style", Vec::new());
        let sr_style_txt = doc.create_text("use { fill: currentColor; }");
        doc.append_child(sr_style, sr_style_txt);
        doc.append_child(sr, sr_style);
        let sr_defs_svg = doc.create_element("svg", vec![("style".into(), "display:none".into())]);
        let sr_sym = doc.create_element(
            "symbol",
            vec![("id".into(), "sh-icon".into()), ("viewBox".into(), "0 0 24 24".into())],
        );
        let sr_path = doc.create_element("path", vec![("d".into(), "M1 1h20v20z".into())]);
        doc.append_child(sr_sym, sr_path);
        doc.append_child(sr_defs_svg, sr_sym);
        doc.append_child(sr, sr_defs_svg);

        let sr_icon_svg = doc.create_element(
            "svg",
            vec![
                ("viewBox".into(), "0 0 24 24".into()),
                ("style".into(), "color:#224466; pointer-events:none;".into()),
            ],
        );
        let sr_use = doc.create_element(
            "use",
            vec![
                ("href".into(), "#sh-icon".into()),
                ("style".into(), "color:#224466;".into()),
            ],
        );
        doc.append_child(sr_icon_svg, sr_use);
        doc.append_child(sr, sr_icon_svg);

        let sr_styles = crate::web::css::compute_styles(&doc, &[], false, 800.0, 600.0, None, None);
        let sr_xml = doc.serialize_svg_xml_styled(sr_icon_svg, &sr_styles);
        assert!(sr_xml.contains("<defs>") && sr_xml.contains("id=\"sh-icon\""), "shadow <use> must resolve symbol: {sr_xml}");
        assert!(sr_xml.contains("M1 1h20v20z"), "shadow <use> symbol path missing: {sr_xml}");
        assert!(sr_xml.contains("<use ") && sr_xml.contains("fill=\"#224466\""), "<use> must receive CSS fill: {sr_xml}");
        assert!(!sr_xml.contains("pointer-events"), "root HTML layout CSS stripped: {sr_xml}");
    }

    #[test]
    fn track10_dom_compaction_defined_import_adopted_and_slotted() {
        assert!(
            std::mem::size_of::<Node>() <= 96,
            "Node size {} exceeds 96 bytes",
            std::mem::size_of::<Node>()
        );

        let mut atoms = AtomTable::default();
        let a1 = atoms.intern("div");
        let a2 = atoms.intern("div");
        assert_eq!(a1, a2);
        assert_eq!(atoms.as_str(a1), "div");

        let mut doc = Document::new();
        let body = doc.create_element("body", vec![]);
        doc.append_child(doc.root, body);
        let ce = doc.create_element("my-widget", vec![]);
        doc.append_child(body, ce);
        assert!(!doc.matches_selector(ce, ":defined"));
        doc.mark_custom_tag_defined("MY-WIDGET");
        assert!(doc.matches_selector(ce, ":defined"));

        let mut src = Document::new();
        let wrap = src.create_element("div", vec![]);
        src.append_child(src.root, wrap);
        let host = src.create_element("card-el", vec![]);
        src.append_child(wrap, host);
        let sr = src.attach_shadow(host, true).unwrap();
        let sr_span = src.create_element("span", vec![("class".into(), "inner".into())]);
        src.append_child(sr, sr_span);
        let tmpl = src.create_element("template", vec![]);
        src.append_child(wrap, tmpl);
        let frag = src.template_content_id(tmpl);
        let tmpl_p = src.create_element("p", vec![]);
        src.append_child(frag, tmpl_p);

        let imported = doc.import_subtree(&src, wrap);
        doc.append_child(body, imported);
        let imp_host = doc.query_selector(imported, "card-el").unwrap();
        let (imp_sr, imp_open) = doc.shadow_root_of(imp_host).expect("shadow root imported");
        assert!(imp_open);
        assert!(doc.query_selector(imp_sr, "span.inner").is_some());
        let imp_tmpl = doc.query_selector(imported, "template").unwrap();
        let imp_frag = doc.template_contents.get(&imp_tmpl).copied().expect("template content imported");
        assert!(doc.query_selector(imp_frag, "p").is_some());

        let v0 = doc.adopted_sheets_ver;
        let sheet = Arc::new(RwLock::new(".inner { color: #ff0000; }".to_string()));
        doc.set_shadow_adopted_sheets(imp_sr, vec![Arc::clone(&sheet)]);
        assert!(doc.adopted_sheets_ver > v0);
        assert_eq!(doc.shadow_styles(imp_sr), vec![".inner { color: #ff0000; }"]);

        let sels = compile_selector_list("::slotted(span):hover, ::slotted(div, span):not([hidden]), ::slotted(*)::before");
        assert_eq!(sels.len(), 3);
        assert_eq!(sels[0].pseudo_el.as_deref(), Some("slotted"));
        assert_eq!(sels[0].pseudo_arg.as_deref(), Some("span:hover"));
        assert_eq!(sels[0].sub_pseudo_el, None);
        assert_eq!(sels[1].pseudo_arg.as_deref(), Some("div:not([hidden]), span:not([hidden])"));
        assert_eq!(sels[2].pseudo_arg.as_deref(), Some("*"));
        assert_eq!(sels[2].sub_pseudo_el.as_deref(), Some("before"));

        let host_sels = compile_selector_list(":HOST(.active) > .item");
        assert_eq!(host_sels.len(), 1);
        let sr_item = doc.create_element("div", vec![("class".into(), "item".into())]);
        let dst_sr = doc.attach_shadow(ce, true).unwrap();
        doc.set_attr(ce, "class", "active");
        doc.append_child(dst_sr, sr_item);
        assert!(doc.matches_compiled(sr_item, &host_sels[0], &MatchState::default()));
    }
}
