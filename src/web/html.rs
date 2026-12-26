use crate::web::dom::{svg_attr_name, svg_tag_name, Document, ElemData, NodeId, NodeKind};

const MAX_DOM_DEPTH: usize = 256;

pub const SVG_NS: &str = "http://www.w3.org/2000/svg";
pub const MATHML_NS: &str = "http://www.w3.org/1998/Math/MathML";

pub fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub fn parse_html(input: &str) -> Document {
    let mut parser = HtmlStreamParser::new();
    parser.feed(input);
    parser.finish()
}

pub fn parse_fragment(input: &str) -> Document {
    parse_html(input)
}

pub fn parse_fragment_with_context(
    input: &str,
    ctx_tag: &str,
    ctx_ns: Option<&str>,
) -> Document {
    let mut parser = HtmlStreamParser::new_fragment(ctx_tag, ctx_ns);
    parser.feed(input);
    parser.finish()
}

#[derive(Clone, Debug)]
enum FmtEntry {
    Marker,
    Elem {
        node: NodeId,
        tag: String,
        attrs: Vec<(String, String)>,
    },
}

#[derive(Clone, Debug)]
enum TokenizerMode {
    Data,
    RawText {
        target: NodeId,
        pushed: bool,
        end_tag: Option<String>,
        decode_entities: bool,
        is_script: bool,
        in_script_comment: bool,
    },
    Plaintext {
        target: NodeId,
    },
}

pub struct HtmlStreamParser {
    doc: Document,
    open: Vec<NodeId>,
    active_formatting: Vec<FmtEntry>,
    buf: String,
    pending_table_text: String,
    mode: TokenizerMode,
    fragment_ctx: Option<String>,
    fragment_ns: Option<String>,
}

impl Default for HtmlStreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl HtmlStreamParser {
    pub fn new() -> Self {
        let doc = Document::new();
        let root = doc.root;
        Self {
            doc,
            open: vec![root],
            active_formatting: Vec::new(),
            buf: String::new(),
            pending_table_text: String::new(),
            mode: TokenizerMode::Data,
            fragment_ctx: None,
            fragment_ns: None,
        }
    }

    pub fn new_fragment(ctx_tag: &str, ctx_ns: Option<&str>) -> Self {
        let mut p = Self::new();
        let ctx_low = ctx_tag.to_ascii_lowercase();
        let resolved_ns = match ctx_ns.filter(|s| !s.is_empty()) {
            Some(ns) => Some(ns.to_string()),
            None if ctx_low == "svg" => Some(SVG_NS.to_string()),
            None if ctx_low == "math" => Some(MATHML_NS.to_string()),
            None => None,
        };

        let is_svg_html_integration = resolved_ns.as_deref() == Some(SVG_NS)
            && matches!(ctx_low.as_str(), "foreignobject" | "desc" | "title");

        if let Some(ns) = resolved_ns {
            if !is_svg_html_integration {
                p.fragment_ns = Some(ns);
            }
        } else {
            let root = p.doc.root;
            match ctx_low.as_str() {
                "textarea" | "title" => {
                    p.mode = TokenizerMode::RawText {
                        target: root,
                        pushed: false,
                        end_tag: None,
                        decode_entities: true,
                        is_script: false,
                        in_script_comment: false,
                    };
                }
                "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" => {
                    p.mode = TokenizerMode::RawText {
                        target: root,
                        pushed: false,
                        end_tag: None,
                        decode_entities: false,
                        is_script: false,
                        in_script_comment: false,
                    };
                }
                "plaintext" => {
                    p.mode = TokenizerMode::Plaintext { target: root };
                }
                _ => {}
            }
        }
        p.fragment_ctx = Some(ctx_low);
        p
    }

    pub fn feed(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.buf.push_str(chunk);
        self.process(false);
    }

    pub fn finish(mut self) -> Document {
        self.process(true);
        self.flush_pending_table_text();
        self.pop_open_to(1);
        self.doc
    }

    fn process(&mut self, eof: bool) {
        loop {
            let progressed = match self.mode {
                TokenizerMode::Data => self.step_data(eof),
                TokenizerMode::RawText { .. } => self.step_raw_text(eof),
                TokenizerMode::Plaintext { target } => {
                    if !self.buf.is_empty() {
                        let text = std::mem::take(&mut self.buf);
                        append_text_coalesced(&mut self.doc, target, &text);
                    }
                    false
                }
            };
            if !progressed {
                break;
            }
        }
    }

    fn step_data(&mut self, eof: bool) -> bool {
        if self.buf.is_empty() {
            return false;
        }
        if let Some(lt) = self.buf.find('<') {
            if lt > 0 {
                let text = self.buf[..lt].to_string();
                self.buf.drain(..lt);
                self.handle_data_text(&text);
                return true;
            }
        } else {
            if eof {
                let text = std::mem::take(&mut self.buf);
                self.handle_data_text(&text);
            } else {
                let cut = trailing_incomplete_entity_pos(&self.buf);
                if cut > 0 {
                    let text = self.buf[..cut].to_string();
                    self.buf.drain(..cut);
                    self.handle_data_text(&text);
                }
            }
            return false;
        }

        let bytes = self.buf.as_bytes();
        if bytes.len() == 1 {
            if !eof {
                return false;
            }
            self.buf.clear();
            self.handle_data_text("<");
            return false;
        }

        match bytes[1] {
            b'!' => self.step_bang(eof),
            b'?' => {
                if let Some(gt) = self.buf[2..].find('>') {
                    self.buf.drain(..2 + gt + 1);
                    true
                } else if eof {
                    self.buf.clear();
                    false
                } else {
                    false
                }
            }
            b'/' => {
                if let Some(gt) = self.buf[2..].find('>') {
                    let tag = parse_end_tag_name(&self.buf[2..2 + gt]);
                    self.buf.drain(..2 + gt + 1);
                    if !tag.is_empty() {
                        self.handle_end_tag(&tag);
                    }
                    true
                } else if eof {
                    let tag = parse_end_tag_name(&self.buf[2..]);
                    self.buf.clear();
                    if !tag.is_empty() {
                        self.handle_end_tag(&tag);
                    }
                    false
                } else {
                    false
                }
            }
            b if b.is_ascii_alphabetic() => {
                if let Some((tag, attrs, self_closing, consumed)) = parse_start_tag(&self.buf, eof)
                {
                    self.buf.drain(..consumed);
                    self.handle_start_tag(tag, attrs, self_closing);
                    true
                } else {
                    false
                }
            }
            _ => {
                self.buf.drain(..1);
                self.handle_data_text("<");
                true
            }
        }
    }

    fn step_bang(&mut self, eof: bool) -> bool {
        if self.buf.len() < 4 && "<!--".starts_with(&self.buf) {
            if eof {
                self.buf.clear();
            }
            return false;
        }
        if self.buf.starts_with("<!--") {
            let rest = &self.buf[4..];
            if rest.is_empty() || (rest == "-" && !eof) {
                if eof {
                    let body = rest.to_string();
                    self.buf.clear();
                    self.handle_comment(&body);
                }
                return false;
            }
            if rest.starts_with('>') {
                self.buf.drain(..5);
                self.handle_comment("");
                return true;
            }
            if rest.starts_with("->") {
                self.buf.drain(..6);
                self.handle_comment("");
                return true;
            }
            if let Some((body_end, after_gt)) = find_comment_end(rest) {
                let body = rest[..body_end].to_string();
                self.buf.drain(..4 + after_gt);
                self.handle_comment(&body);
                return true;
            }
            if eof {
                let body = rest.to_string();
                self.buf.clear();
                self.handle_comment(&body);
            }
            return false;
        }

        if self.buf.len() < 9 && "<![CDATA[".starts_with(&self.buf) {
            if eof {
                self.buf.clear();
            }
            return false;
        }
        if self.buf.starts_with("<![CDATA[") {
            let rest = &self.buf[9..];
            if let Some(end) = rest.find("]]>") {
                let body = rest[..end].to_string();
                self.buf.drain(..9 + end + 3);
                self.handle_cdata(&body);
                return true;
            }
            if eof {
                let body = rest.to_string();
                self.buf.clear();
                self.handle_cdata(&body);
            }
            return false;
        }

        if let Some(gt) = self.buf[2..].find('>') {
            self.buf.drain(..2 + gt + 1);
            true
        } else if eof {
            self.buf.clear();
            false
        } else {
            false
        }
    }

    fn step_raw_text(&mut self, eof: bool) -> bool {
        if self.buf.is_empty() {
            return false;
        }
        let TokenizerMode::RawText {
            target,
            pushed,
            ref end_tag,
            decode_entities,
            is_script,
            mut in_script_comment,
        } = self.mode
        else {
            return false;
        };

        let Some(tag) = end_tag.clone() else {
            let cut = if eof || !decode_entities {
                self.buf.len()
            } else {
                trailing_incomplete_entity_pos(&self.buf)
            };
            if cut > 0 {
                let text = self.buf[..cut].to_string();
                self.buf.drain(..cut);
                self.emit_raw_chunk(target, &text, decode_entities, false);
            }
            return false;
        };

        let is_textarea = tag == "textarea";
        if is_script {
            let bytes = self.buf.as_bytes();
            let mut pos = 0usize;
            let mut found_close: Option<(usize, usize)> = None;
            while pos < bytes.len() {
                if !in_script_comment {
                    if bytes[pos] == b'<' {
                        let rem = &bytes[pos..];
                        if rem.len() < 4 && b"<!--".starts_with(rem) && !eof {
                            break;
                        }
                        if rem.starts_with(b"<!--") {
                            in_script_comment = true;
                            pos += 4;
                            continue;
                        }
                        if rem.len() < 8 {
                            if rem.eq_ignore_ascii_case(&b"</script"[..rem.len()]) && !eof {
                                break;
                            }
                        } else if rem[..8].eq_ignore_ascii_case(b"</script") {
                            if rem.len() == 8 {
                                if !eof {
                                    break;
                                }
                                found_close = Some((pos, bytes.len()));
                                break;
                            }
                            if matches!(
                                rem[8],
                                b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'
                            ) {
                                if let Some(rel_gt) = rem[8..].iter().position(|&b| b == b'>') {
                                    found_close = Some((pos, pos + 8 + rel_gt + 1));
                                    break;
                                }
                                if !eof {
                                    break;
                                }
                                found_close = Some((pos, bytes.len()));
                                break;
                            }
                        }
                    }
                    pos += 1;
                } else {
                    if bytes[pos] == b'-' {
                        let rem = &bytes[pos..];
                        if rem.starts_with(b"-->") {
                            in_script_comment = false;
                            pos += 3;
                            continue;
                        }
                        if rem.starts_with(b"--!>") {
                            in_script_comment = false;
                            pos += 4;
                            continue;
                        }
                        if !eof && (rem == b"-" || rem == b"--" || rem == b"--!") {
                            break;
                        }
                    }
                    pos += 1;
                }
            }

            if let Some((close_start, after_gt)) = found_close {
                let text = self.buf[..close_start].to_string();
                self.buf.drain(..after_gt);
                self.emit_raw_chunk(target, &text, false, false);
                if pushed && self.open.last() == Some(&target) {
                    self.open.pop();
                }
                self.mode = TokenizerMode::Data;
                return true;
            }
            if let TokenizerMode::RawText {
                in_script_comment: ref mut flag,
                ..
            } = self.mode
            {
                *flag = in_script_comment;
            }
            if pos > 0 {
                let text = self.buf[..pos].to_string();
                self.buf.drain(..pos);
                self.emit_raw_chunk(target, &text, false, false);
            }
            return false;
        }

        match scan_raw_close(&self.buf, &tag, eof) {
            RawCloseScan::Found {
                close_start,
                after_gt,
            } => {
                let text = self.buf[..close_start].to_string();
                self.buf.drain(..after_gt);
                self.emit_raw_chunk(target, &text, decode_entities, is_textarea);
                if pushed && self.open.last() == Some(&target) {
                    self.open.pop();
                }
                self.mode = TokenizerMode::Data;
                true
            }
            RawCloseScan::HoldFrom(mut safe_end) => {
                if !eof && decode_entities {
                    safe_end = safe_end.min(trailing_incomplete_entity_pos(&self.buf[..safe_end]));
                }
                if safe_end > 0 {
                    let text = self.buf[..safe_end].to_string();
                    self.buf.drain(..safe_end);
                    self.emit_raw_chunk(target, &text, decode_entities, is_textarea);
                }
                false
            }
        }
    }

    fn emit_raw_chunk(&mut self, target: NodeId, raw: &str, decode: bool, is_textarea: bool) {
        if raw.is_empty() {
            return;
        }
        let content = if decode {
            decode_entities_with_mode(raw, false)
        } else {
            raw.to_string()
        };
        if content.is_empty() {
            return;
        }
        if is_textarea {
            if let Some(e) = self.doc.elem_mut(target) {
                e.value.push_str(&content);
            }
        }
        append_text_coalesced(&mut self.doc, target, &content);
    }
}

impl HtmlStreamParser {
    fn active_foreign_ns(&self) -> Option<&str> {
        if self.open.len() <= 1 {
            return self.fragment_ns.as_deref();
        }
        let cur = *self.open.last()?;
        let e = self.doc.elem(cur)?;
        let ns = e.ns.as_deref()?;
        if is_html_integration_point(ns, e) {
            return None;
        }
        Some(ns)
    }

    fn is_in_mathml_text_integration_point(&self) -> bool {
        if self.open.len() <= 1 {
            return self.fragment_ns.as_deref() == Some(MATHML_NS)
                && self
                    .fragment_ctx
                    .as_deref()
                    .is_some_and(is_mathml_text_integration_tag);
        }
        self.open
            .last()
            .and_then(|&id| self.doc.elem(id))
            .is_some_and(|e| {
                e.ns.as_deref() == Some(MATHML_NS) && is_mathml_text_integration_tag(&e.tag)
            })
    }

    fn is_in_foster_table_container(&self) -> bool {
        self.open
            .last()
            .and_then(|&id| self.doc.elem(id))
            .is_some_and(|e| e.ns.is_none() && is_foster_table_container(&e.tag))
    }

    fn foster_target(&self) -> Option<(NodeId, Option<NodeId>)> {
        for pos in (1..self.open.len()).rev() {
            let id = self.open[pos];
            let Some(e) = self.doc.elem(id) else {
                continue;
            };
            if e.ns.is_none() && e.tag == "template" {
                return Some((id, None));
            }
            if e.ns.is_none() && e.tag == "table" {
                if let Some(parent) = self.doc.parent_of(id) {
                    return Some((parent, Some(id)));
                }
                return Some((self.open[pos - 1], None));
            }
        }
        None
    }

    fn insert_node_html(&mut self, node: NodeId) {
        if self.is_in_foster_table_container() {
            if let Some((foster_parent, ref_child)) = self.foster_target() {
                self.doc.insert_before(foster_parent, node, ref_child);
                return;
            }
        }
        let parent = *self.open.last().unwrap_or(&self.doc.root);
        self.doc.append_child(parent, node);
    }

    fn insert_html_element_raw(&mut self, tag: &str, attrs: Vec<(String, String)>) -> NodeId {
        let node = self.doc.create_element(tag, attrs);
        self.insert_node_html(node);
        if self.open.len() < MAX_DOM_DEPTH {
            self.open.push(node);
        }
        node
    }

    fn handle_data_text(&mut self, raw: &str) {
        let decoded = decode_entities_with_mode(raw, false);
        if decoded.is_empty() {
            return;
        }
        if self.is_in_foster_table_container() {
            self.pending_table_text.push_str(&decoded);
            return;
        }
        if self.active_foreign_ns().is_none() {
            self.reconstruct_active_formatting();
        }
        let parent = *self.open.last().unwrap_or(&self.doc.root);
        append_text_coalesced(&mut self.doc, parent, &decoded);
    }

    fn flush_pending_table_text(&mut self) {
        if self.pending_table_text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.pending_table_text);
        let all_ws = text
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'));
        if all_ws {
            let parent = *self.open.last().unwrap_or(&self.doc.root);
            append_text_coalesced(&mut self.doc, parent, &text);
        } else {
            self.reconstruct_active_formatting();
            if self.is_in_foster_table_container() {
                if let Some((foster_parent, ref_child)) = self.foster_target() {
                    insert_text_before_coalesced(&mut self.doc, foster_parent, ref_child, &text);
                    return;
                }
            }
            let parent = *self.open.last().unwrap_or(&self.doc.root);
            append_text_coalesced(&mut self.doc, parent, &text);
        }
    }

    fn handle_comment(&mut self, body: &str) {
        self.flush_pending_table_text();
        let parent = *self.open.last().unwrap_or(&self.doc.root);
        let cid = self.doc.create_comment(body);
        self.doc.append_child(parent, cid);
    }

    fn handle_cdata(&mut self, body: &str) {
        self.flush_pending_table_text();
        if self.active_foreign_ns().is_some() && !body.is_empty() {
            let parent = *self.open.last().unwrap_or(&self.doc.root);
            append_text_coalesced(&mut self.doc, parent, body);
        }
    }

    fn handle_start_tag(
        &mut self,
        tag: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    ) {
        self.flush_pending_table_text();

        let foreign_ns = self.active_foreign_ns().map(str::to_string);
        if let Some(ns) = foreign_ns {
            let math_text_html = self.is_in_mathml_text_integration_point()
                && tag != "mglyph"
                && tag != "malignmark";
            if !math_text_html {
                if is_foreign_breakout_tag(&tag, &attrs) {
                    while self.open.len() > 1 {
                        let should_pop = self
                            .open
                            .last()
                            .and_then(|&id| self.doc.elem(id))
                            .is_some_and(|e| {
                                let Some(ens) = e.ns.as_deref() else {
                                    return false;
                                };
                                !is_html_integration_point(ens, e)
                                    && !(ens == MATHML_NS
                                        && is_mathml_text_integration_tag(&e.tag))
                            });
                        if !should_pop {
                            break;
                        }
                        self.open.pop();
                    }
                } else {
                    let parent = *self.open.last().unwrap_or(&self.doc.root);
                    let node = create_elem(&mut self.doc, Some(&ns), &tag, attrs);
                    self.doc.append_child(parent, node);
                    if !self_closing && self.open.len() < MAX_DOM_DEPTH {
                        self.open.push(node);
                    }
                    return;
                }
            }
        }

        if tag == "svg" || tag == "math" {
            self.reconstruct_active_formatting();
            let ns = if tag == "svg" { SVG_NS } else { MATHML_NS };
            let node = create_elem(&mut self.doc, Some(ns), &tag, attrs);
            self.insert_node_html(node);
            if !self_closing && self.open.len() < MAX_DOM_DEPTH {
                self.open.push(node);
            }
            return;
        }

        if tag == "a" {
            if let Some((_, old_a)) = self.find_active_formatting_tag_after_marker("a") {
                self.run_adoption_agency("a");
                self.remove_from_active_formatting(old_a);
                if let Some(pos) = self.open.iter().position(|&id| id == old_a) {
                    self.open.remove(pos);
                }
            }
        }

        self.auto_close_before(&tag);

        if should_reconstruct_before(&tag) {
            self.reconstruct_active_formatting();
        }

        let fmt_attrs = if is_formatting_tag(&tag) {
            Some(attrs.clone())
        } else {
            None
        };
        let node = self.doc.create_element(&tag, attrs);
        if is_table_allowed_child(&tag) {
            let parent = *self.open.last().unwrap_or(&self.doc.root);
            self.doc.append_child(parent, node);
        } else {
            self.insert_node_html(node);
        }

        if tag == "plaintext" {
            self.mode = TokenizerMode::Plaintext { target: node };
        } else if is_html_raw_text_tag(&tag) {
            let pushed = if self.open.len() < MAX_DOM_DEPTH {
                self.open.push(node);
                true
            } else {
                false
            };
            let decode = matches!(tag.as_str(), "textarea" | "title");
            let is_script = tag == "script";
            self.mode = TokenizerMode::RawText {
                target: node,
                pushed,
                end_tag: Some(tag),
                decode_entities: decode,
                is_script,
                in_script_comment: false,
            };
        } else if !is_void_tag(&tag) && self.open.len() < MAX_DOM_DEPTH {
            self.open.push(node);
            if let Some(fa) = fmt_attrs {
                self.push_active_formatting(node, tag, fa);
            } else if is_marker_tag(&tag) {
                self.active_formatting.push(FmtEntry::Marker);
            }
        }
    }

    fn handle_end_tag(&mut self, tag: &str) {
        self.flush_pending_table_text();

        if self.active_foreign_ns().is_some() {
            for pos in (1..self.open.len()).rev() {
                let Some(e) = self.doc.elem(self.open[pos]) else {
                    continue;
                };
                if e.tag.eq_ignore_ascii_case(tag) {
                    self.pop_open_to(pos);
                    return;
                }
                if matches!(e.tag.as_str(), "template" | "svg" | "math") {
                    return;
                }
            }
            return;
        }

        if is_formatting_tag(tag) {
            self.run_adoption_agency(tag);
        } else {
            self.close_html_tag(tag);
        }
    }

    fn close_html_tag(&mut self, tag: &str) {
        let table_inner = matches!(
            tag,
            "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" | "caption" | "colgroup"
        );
        for pos in (1..self.open.len()).rev() {
            let Some(e) = self.doc.elem(self.open[pos]) else {
                continue;
            };
            if e.tag.eq_ignore_ascii_case(tag) {
                self.pop_open_to(pos);
                return;
            }
            if matches!(e.tag.as_str(), "template" | "svg" | "math") {
                return;
            }
            if table_inner && e.ns.is_none() && e.tag == "table" {
                return;
            }
        }
    }

    fn pop_open_to(&mut self, new_len: usize) {
        let target_len = new_len.max(1).min(self.open.len());
        while self.open.len() > target_len {
            if let Some(popped) = self.open.pop() {
                let html_tag = self
                    .doc
                    .elem(popped)
                    .filter(|e| e.ns.is_none())
                    .map(|e| e.tag.clone());
                if let Some(tag) = html_tag {
                    if is_marker_tag(&tag) {
                        self.clear_active_formatting_to_last_marker();
                    }
                    if tag == "template" {
                        finalize_declarative_shadow_template(&mut self.doc, popped);
                    }
                }
            }
        }
    }

    fn push_active_formatting(
        &mut self,
        node: NodeId,
        tag: String,
        attrs: Vec<(String, String)>,
    ) {
        let mut match_count = 0usize;
        let mut earliest_idx = None;
        for idx in (0..self.active_formatting.len()).rev() {
            match &self.active_formatting[idx] {
                FmtEntry::Marker => break,
                FmtEntry::Elem {
                    tag: etag,
                    attrs: eattrs,
                    ..
                } => {
                    if etag == &tag && eattrs == &attrs {
                        match_count += 1;
                        earliest_idx = Some(idx);
                    }
                }
            }
        }
        if match_count >= 3 {
            if let Some(idx) = earliest_idx {
                self.active_formatting.remove(idx);
            }
        }
        self.active_formatting
            .push(FmtEntry::Elem { node, tag, attrs });
    }

    fn clear_active_formatting_to_last_marker(&mut self) {
        while let Some(entry) = self.active_formatting.pop() {
            if matches!(entry, FmtEntry::Marker) {
                break;
            }
        }
    }

    fn find_active_formatting_tag_after_marker(&self, tag: &str) -> Option<(usize, NodeId)> {
        for idx in (0..self.active_formatting.len()).rev() {
            match &self.active_formatting[idx] {
                FmtEntry::Marker => return None,
                FmtEntry::Elem {
                    node, tag: etag, ..
                } if etag == tag => return Some((idx, *node)),
                _ => {}
            }
        }
        None
    }

    fn find_in_active_formatting(&self, target: NodeId) -> Option<usize> {
        self.active_formatting.iter().position(|e| {
            matches!(e, FmtEntry::Elem { node, .. } if *node == target)
        })
    }

    fn remove_from_active_formatting(&mut self, target: NodeId) {
        if let Some(idx) = self.find_in_active_formatting(target) {
            self.active_formatting.remove(idx);
        }
    }

    fn reconstruct_active_formatting(&mut self) {
        if self.active_formatting.is_empty() {
            return;
        }
        let mut entry_idx = self.active_formatting.len() - 1;
        match &self.active_formatting[entry_idx] {
            FmtEntry::Marker => return,
            FmtEntry::Elem { node, .. } if self.open.contains(node) => return,
            _ => {}
        }
        while entry_idx > 0 {
            let prev = entry_idx - 1;
            match &self.active_formatting[prev] {
                FmtEntry::Marker => break,
                FmtEntry::Elem { node, .. } if self.open.contains(node) => break,
                _ => entry_idx = prev,
            }
        }
        while entry_idx < self.active_formatting.len() {
            let (tag, attrs) = match &self.active_formatting[entry_idx] {
                FmtEntry::Elem { tag, attrs, .. } => (tag.clone(), attrs.clone()),
                FmtEntry::Marker => break,
            };
            let new_node = self.insert_html_element_raw(&tag, attrs);
            if let FmtEntry::Elem { ref mut node, .. } = self.active_formatting[entry_idx] {
                *node = new_node;
            }
            entry_idx += 1;
        }
    }

    fn run_adoption_agency(&mut self, subject: &str) {
        if let Some(&cur) = self.open.last() {
            let matches_subject = self
                .doc
                .elem(cur)
                .is_some_and(|e| e.ns.is_none() && e.tag == subject);
            if matches_subject && self.find_in_active_formatting(cur).is_none() {
                self.open.pop();
                return;
            }
        }

        for _outer in 0..8 {
            let Some((fmt_idx, fmt_node)) = self.find_active_formatting_tag_after_marker(subject)
            else {
                self.close_html_tag(subject);
                return;
            };
            let (fmt_tag, fmt_attrs) = match &self.active_formatting[fmt_idx] {
                FmtEntry::Elem { tag, attrs, .. } => (tag.clone(), attrs.clone()),
                FmtEntry::Marker => return,
            };

            let Some(fmt_open_idx) = self.open.iter().position(|&id| id == fmt_node) else {
                self.active_formatting.remove(fmt_idx);
                return;
            };
            if fmt_open_idx == 0 {
                return;
            }

            let out_of_scope = self.open[fmt_open_idx + 1..].iter().any(|&id| {
                self.doc
                    .elem(id)
                    .is_some_and(|e| is_default_scope_boundary(&e.tag))
            });
            if out_of_scope {
                return;
            }

            let furthest_block_pos = self.open[fmt_open_idx + 1..].iter().position(|&id| {
                self.doc
                    .elem(id)
                    .is_some_and(|e| e.ns.is_none() && is_special_tag(&e.tag))
            });

            let Some(fb_rel) = furthest_block_pos else {
                self.pop_open_to(fmt_open_idx);
                self.remove_from_active_formatting(fmt_node);
                return;
            };

            let furthest_block_idx = fmt_open_idx + 1 + fb_rel;
            let furthest_block = self.open[furthest_block_idx];
            let common_ancestor = self.open[fmt_open_idx - 1];
            let mut bookmark = fmt_idx;
            let mut node_open_idx = furthest_block_idx;
            let mut last_node = furthest_block;
            let mut inner_counter = 0usize;

            loop {
                inner_counter += 1;
                if node_open_idx == 0 {
                    break;
                }
                node_open_idx -= 1;
                let cur_node = self.open[node_open_idx];
                if cur_node == fmt_node {
                    break;
                }

                let mut node_fmt_idx = self.find_in_active_formatting(cur_node);
                if inner_counter > 3 {
                    if let Some(nfi) = node_fmt_idx {
                        self.active_formatting.remove(nfi);
                        if nfi < bookmark {
                            bookmark -= 1;
                        }
                        node_fmt_idx = None;
                    }
                }

                let Some(nfi) = node_fmt_idx else {
                    self.open.remove(node_open_idx);
                    continue;
                };

                let (ctag, cattrs) = match &self.active_formatting[nfi] {
                    FmtEntry::Elem { tag, attrs, .. } => (tag.clone(), attrs.clone()),
                    FmtEntry::Marker => continue,
                };
                let new_elem = self.doc.create_element(&ctag, cattrs);
                if let FmtEntry::Elem { ref mut node, .. } = self.active_formatting[nfi] {
                    *node = new_elem;
                }
                self.open[node_open_idx] = new_elem;
                if last_node == furthest_block {
                    bookmark = nfi + 1;
                }
                self.doc.append_child(new_elem, last_node);
                last_node = new_elem;
            }

            let common_is_foster = self
                .doc
                .elem(common_ancestor)
                .is_some_and(|e| e.ns.is_none() && is_foster_table_container(&e.tag));
            if common_is_foster {
                if let Some((fp, ref_child)) = self.foster_target() {
                    self.doc.insert_before(fp, last_node, ref_child);
                } else {
                    self.doc.append_child(common_ancestor, last_node);
                }
            } else {
                self.doc.append_child(common_ancestor, last_node);
            }

            let new_fmt = self.doc.create_element(&fmt_tag, fmt_attrs.clone());
            let fb_children = self.doc.children_of(furthest_block);
            for child in fb_children {
                self.doc.append_child(new_fmt, child);
            }
            self.doc.append_child(furthest_block, new_fmt);

            if let Some(old_fi) = self.find_in_active_formatting(fmt_node) {
                self.active_formatting.remove(old_fi);
                if old_fi < bookmark {
                    bookmark -= 1;
                }
            }
            let insert_at = bookmark.min(self.active_formatting.len());
            self.active_formatting.insert(
                insert_at,
                FmtEntry::Elem {
                    node: new_fmt,
                    tag: fmt_tag,
                    attrs: fmt_attrs,
                },
            );

            if let Some(old_oi) = self.open.iter().position(|&id| id == fmt_node) {
                self.open.remove(old_oi);
            }
            if let Some(fb_pos) = self.open.iter().position(|&id| id == furthest_block) {
                self.open.insert(fb_pos + 1, new_fmt);
            }
        }
    }

    fn find_table_scope_ancestor(&self, tags: &[&str], stop_at_table: bool) -> Option<usize> {
        for pos in (1..self.open.len()).rev() {
            let Some(e) = self.doc.elem(self.open[pos]) else {
                continue;
            };
            if matches!(e.tag.as_str(), "template" | "svg" | "math") {
                return None;
            }
            if e.ns.is_none() && tags.contains(&e.tag.as_str()) {
                return Some(pos);
            }
            if stop_at_table && e.ns.is_none() && e.tag == "table" {
                return None;
            }
        }
        None
    }

    fn auto_close_before(&mut self, next_tag: &str) {
        if self
            .open
            .last()
            .and_then(|&id| self.doc.elem(id))
            .is_some_and(|e| e.ns.is_none() && e.tag == "colgroup")
            && !matches!(next_tag, "col" | "template")
        {
            self.pop_open_to(self.open.len() - 1);
        }

        match next_tag {
            "td" | "th" => {
                if let Some(tr_pos) = self.find_table_scope_ancestor(&["tr"], true) {
                    if self.open.len() > tr_pos + 1 {
                        self.pop_open_to(tr_pos + 1);
                    }
                    return;
                }
                if let Some(pos) = self.find_table_scope_ancestor(
                    &["tbody", "thead", "tfoot", "table"],
                    false,
                ) {
                    self.pop_open_to(pos + 1);
                    let ancestor_id = self.open[pos];
                    if self
                        .doc
                        .elem(ancestor_id)
                        .is_some_and(|e| e.tag == "table")
                    {
                        let tbody = self.doc.create_element("tbody", Vec::new());
                        self.doc.append_child(ancestor_id, tbody);
                        if self.open.len() < MAX_DOM_DEPTH {
                            self.open.push(tbody);
                        }
                    }
                    let sec_id = *self.open.last().unwrap_or(&self.doc.root);
                    let tr = self.doc.create_element("tr", Vec::new());
                    self.doc.append_child(sec_id, tr);
                    if self.open.len() < MAX_DOM_DEPTH {
                        self.open.push(tr);
                    }
                    return;
                }
                if self.fragment_ctx.as_deref() == Some("tr") {
                    if self.find_table_scope_ancestor(&["td", "th"], true).is_some() {
                        self.pop_open_to(1);
                    }
                }
                return;
            }
            "tr" => {
                if let Some(pos) = self.find_table_scope_ancestor(
                    &["tbody", "thead", "tfoot", "table"],
                    false,
                ) {
                    self.pop_open_to(pos + 1);
                    let ancestor_id = self.open[pos];
                    if self
                        .doc
                        .elem(ancestor_id)
                        .is_some_and(|e| e.tag == "table")
                    {
                        let tbody = self.doc.create_element("tbody", Vec::new());
                        self.doc.append_child(ancestor_id, tbody);
                        if self.open.len() < MAX_DOM_DEPTH {
                            self.open.push(tbody);
                        }
                    }
                    return;
                }
                if self
                    .fragment_ctx
                    .as_deref()
                    .is_some_and(|c| matches!(c, "table" | "tbody" | "thead" | "tfoot"))
                {
                    if self.find_table_scope_ancestor(&["tr"], true).is_some() {
                        self.pop_open_to(1);
                    }
                }
                return;
            }
            "thead" | "tbody" | "tfoot" | "caption" | "colgroup" => {
                if let Some(pos) = self.find_table_scope_ancestor(&["table"], false) {
                    self.pop_open_to(pos + 1);
                }
                return;
            }
            "col" => {
                if let Some(cg_pos) = self.find_table_scope_ancestor(&["colgroup"], true) {
                    self.pop_open_to(cg_pos + 1);
                    return;
                }
                if let Some(table_pos) = self.find_table_scope_ancestor(&["table"], false) {
                    self.pop_open_to(table_pos + 1);
                    let table_id = self.open[table_pos];
                    let cg = self.doc.create_element("colgroup", Vec::new());
                    self.doc.append_child(table_id, cg);
                    if self.open.len() < MAX_DOM_DEPTH {
                        self.open.push(cg);
                    }
                }
                return;
            }
            "li" => {
                if let Some(pos) = self.open.iter().rposition(|&id| {
                    self.doc
                        .elem(id)
                        .is_some_and(|e| e.ns.is_none() && matches!(e.tag.as_str(), "ul" | "ol"))
                }) {
                    let blocked = self.open[pos + 1..].iter().any(|&id| {
                        self.doc.elem(id).is_some_and(|e| {
                            matches!(e.tag.as_str(), "table" | "template" | "svg" | "math")
                        })
                    });
                    if !blocked
                        && self.open[pos + 1..]
                            .iter()
                            .any(|&id| self.doc.elem(id).is_some_and(|e| e.tag == "li"))
                    {
                        self.pop_open_to(pos + 1);
                    }
                }
            }
            _ => {}
        }

        if closes_p(next_tag) {
            for idx in (1..self.open.len()).rev() {
                let Some(tag) = self.doc.elem(self.open[idx]).map(|e| e.tag.as_str()) else {
                    continue;
                };
                if tag == "p" {
                    self.pop_open_to(idx);
                    break;
                }
                if is_p_scope_boundary(tag) {
                    break;
                }
            }
        }

        let top_tag = self
            .open
            .last()
            .and_then(|&id| self.doc.elem(id))
            .map(|e| e.tag.as_str());
        let should_close = match (top_tag, next_tag) {
            (Some("dt" | "dd"), "dt" | "dd") => true,
            (Some("option"), "option" | "optgroup") => true,
            (Some("optgroup"), "optgroup") => true,
            (Some("head"), "body") => true,
            _ => false,
        };
        if should_close && self.open.len() > 1 {
            self.pop_open_to(self.open.len() - 1);
        }
    }
}

fn closes_p(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "table"
            | "form"
            | "header"
            | "footer"
            | "main"
            | "section"
            | "article"
            | "nav"
            | "aside"
            | "blockquote"
            | "pre"
            | "hr"
            | "dl"
            | "dt"
            | "dd"
            | "fieldset"
            | "figure"
            | "figcaption"
            | "address"
            | "details"
            | "summary"
            | "dialog"
            | "hgroup"
            | "menu"
            | "search"
    )
}

fn is_p_scope_boundary(tag: &str) -> bool {
    matches!(
        tag,
        "table" | "td" | "th" | "caption" | "button" | "template" | "svg" | "math" | "body" | "html"
    )
}

fn is_html_raw_text_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "textarea" | "title" | "xmp" | "iframe" | "noembed" | "noframes"
    )
}

fn is_formatting_tag(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "b"
            | "big"
            | "code"
            | "em"
            | "font"
            | "i"
            | "nobr"
            | "s"
            | "small"
            | "strike"
            | "strong"
            | "tt"
            | "u"
    )
}

fn is_marker_tag(tag: &str) -> bool {
    matches!(
        tag,
        "applet" | "marquee" | "object" | "th" | "td" | "caption" | "template"
    )
}

fn is_special_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "applet"
            | "area"
            | "article"
            | "aside"
            | "base"
            | "basefont"
            | "bgsound"
            | "blockquote"
            | "body"
            | "br"
            | "button"
            | "caption"
            | "center"
            | "col"
            | "colgroup"
            | "dd"
            | "details"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "embed"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "frame"
            | "frameset"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "iframe"
            | "img"
            | "input"
            | "keygen"
            | "li"
            | "link"
            | "listing"
            | "main"
            | "marquee"
            | "menu"
            | "meta"
            | "nav"
            | "noembed"
            | "noframes"
            | "noscript"
            | "object"
            | "ol"
            | "p"
            | "param"
            | "plaintext"
            | "pre"
            | "script"
            | "search"
            | "section"
            | "select"
            | "source"
            | "style"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "template"
            | "textarea"
            | "tfoot"
            | "th"
            | "thead"
            | "title"
            | "tr"
            | "track"
            | "ul"
            | "wbr"
            | "xmp"
    )
}

fn is_default_scope_boundary(tag: &str) -> bool {
    matches!(
        tag,
        "applet"
            | "caption"
            | "html"
            | "table"
            | "td"
            | "th"
            | "marquee"
            | "object"
            | "template"
            | "svg"
            | "math"
    )
}

fn is_foster_table_container(tag: &str) -> bool {
    matches!(tag, "table" | "tbody" | "thead" | "tfoot" | "tr")
}

fn is_table_allowed_child(tag: &str) -> bool {
    matches!(
        tag,
        "caption"
            | "colgroup"
            | "col"
            | "tbody"
            | "thead"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "style"
            | "script"
            | "template"
    )
}

fn should_reconstruct_before(tag: &str) -> bool {
    !matches!(
        tag,
        "html"
            | "head"
            | "body"
            | "p"
            | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "colgroup"
            | "col"
            | "form"
            | "header"
            | "footer"
            | "main"
            | "section"
            | "article"
            | "nav"
            | "aside"
            | "blockquote"
            | "pre"
            | "hr"
            | "fieldset"
            | "figure"
            | "figcaption"
            | "address"
            | "details"
            | "summary"
            | "dialog"
            | "hgroup"
            | "menu"
            | "search"
            | "template"
            | "script"
            | "style"
            | "link"
            | "meta"
            | "title"
            | "base"
            | "noscript"
            | "option"
            | "optgroup"
    )
}

fn is_html_integration_point(ns: &str, elem: &ElemData) -> bool {
    if ns == SVG_NS {
        return elem.tag.eq_ignore_ascii_case("foreignObject")
            || elem.tag.eq_ignore_ascii_case("desc")
            || elem.tag.eq_ignore_ascii_case("title");
    }
    if ns == MATHML_NS && elem.tag.eq_ignore_ascii_case("annotation-xml") {
        return elem.get_attr("encoding").is_some_and(|enc| {
            let trimmed = enc.trim();
            trimmed.eq_ignore_ascii_case("text/html")
                || trimmed.eq_ignore_ascii_case("application/xhtml+xml")
        });
    }
    false
}

fn is_mathml_text_integration_tag(tag: &str) -> bool {
    matches!(tag, "mi" | "mo" | "mn" | "ms" | "mtext")
}

fn is_foreign_breakout_tag(tag: &str, attrs: &[(String, String)]) -> bool {
    if tag == "font" {
        return attrs
            .iter()
            .any(|(k, _)| matches!(k.as_str(), "color" | "face" | "size"));
    }
    matches!(
        tag,
        "b" | "big"
            | "blockquote"
            | "body"
            | "br"
            | "center"
            | "code"
            | "dd"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "embed"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "hr"
            | "i"
            | "img"
            | "li"
            | "listing"
            | "menu"
            | "meta"
            | "nobr"
            | "ol"
            | "p"
            | "pre"
            | "ruby"
            | "s"
            | "small"
            | "span"
            | "strong"
            | "strike"
            | "sub"
            | "sup"
            | "table"
            | "tt"
            | "u"
            | "ul"
            | "var"
    )
}

enum RawCloseScan {
    Found { close_start: usize, after_gt: usize },
    HoldFrom(usize),
}

fn scan_raw_close(buf: &str, tag: &str, eof: bool) -> RawCloseScan {
    let bytes = buf.as_bytes();
    let needle = tag.as_bytes();
    let pat_len = 2 + needle.len();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rem = &bytes[i..];
            if rem.len() < pat_len {
                let prefix = [b'<', b'/'];
                let ok = rem.iter().enumerate().all(|(k, &b)| {
                    if k < 2 {
                        b == prefix[k]
                    } else {
                        b.eq_ignore_ascii_case(&needle[k - 2])
                    }
                });
                if ok && !eof {
                    return RawCloseScan::HoldFrom(i);
                }
            } else if rem[1] == b'/' && rem[2..pat_len].eq_ignore_ascii_case(needle) {
                if rem.len() == pat_len {
                    if !eof {
                        return RawCloseScan::HoldFrom(i);
                    }
                    return RawCloseScan::Found {
                        close_start: i,
                        after_gt: bytes.len(),
                    };
                }
                if matches!(
                    rem[pat_len],
                    b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'
                ) {
                    if let Some(rel_gt) = rem[pat_len..].iter().position(|&b| b == b'>') {
                        return RawCloseScan::Found {
                            close_start: i,
                            after_gt: i + pat_len + rel_gt + 1,
                        };
                    }
                    if !eof {
                        return RawCloseScan::HoldFrom(i);
                    }
                    return RawCloseScan::Found {
                        close_start: i,
                        after_gt: bytes.len(),
                    };
                }
            }
        }
        i += 1;
    }
    RawCloseScan::HoldFrom(bytes.len())
}

fn find_comment_end(rest: &str) -> Option<(usize, usize)> {
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'-' && bytes[i + 1] == b'-' {
            if bytes[i + 2] == b'>' {
                return Some((i, i + 3));
            }
            if i + 3 < bytes.len() && bytes[i + 2] == b'!' && bytes[i + 3] == b'>' {
                return Some((i, i + 4));
            }
        }
        i += 1;
    }
    None
}

fn parse_end_tag_name(raw: &str) -> String {
    let trimmed = raw.trim_start();
    let end = trimmed
        .bytes()
        .position(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'/' | b'>'))
        .unwrap_or(trimmed.len());
    trimmed[..end].to_ascii_lowercase()
}

fn parse_start_tag(buf: &str, eof: bool) -> Option<(String, Vec<(String, String)>, bool, usize)> {
    let bytes = buf.as_bytes();
    let mut i = 1usize;
    while i < bytes.len()
        && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'/' | b'>')
    {
        i += 1;
    }
    if i == bytes.len() && !eof {
        return None;
    }
    let tag = buf[1..i].to_ascii_lowercase();
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut self_closing = false;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return eof.then_some((tag, attrs, self_closing, bytes.len()));
        }
        if bytes[i] == b'>' {
            return Some((tag, attrs, self_closing, i + 1));
        }
        if bytes[i] == b'/' {
            if i + 1 >= bytes.len() {
                if !eof {
                    return None;
                }
                self_closing = true;
                return Some((tag, attrs, self_closing, bytes.len()));
            }
            if bytes[i + 1] == b'>' {
                self_closing = true;
                return Some((tag, attrs, self_closing, i + 2));
            }
            i += 1;
            continue;
        }

        let name_start = i;
        while i < bytes.len()
            && !matches!(
                bytes[i],
                b'=' | b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'
            )
        {
            i += 1;
        }
        if i >= bytes.len() && !eof {
            return None;
        }
        let name = buf[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() && !eof {
            return None;
        }

        let val = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return if eof {
                    if !name.is_empty() && !attrs.iter().any(|(k, _)| k == &name) {
                        attrs.push((name, String::new()));
                    }
                    Some((tag, attrs, self_closing, bytes.len()))
                } else {
                    None
                };
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                if i >= bytes.len() {
                    return if eof {
                        let v = decode_entities_with_mode(&buf[vs..], true);
                        if !name.is_empty() && !attrs.iter().any(|(k, _)| k == &name) {
                            attrs.push((name, v));
                        }
                        Some((tag, attrs, self_closing, bytes.len()))
                    } else {
                        None
                    };
                }
                let v = decode_entities_with_mode(&buf[vs..i], true);
                i += 1;
                v
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                if i >= bytes.len() && !eof {
                    return None;
                }
                let raw_val = &buf[vs..i];
                if raw_val.ends_with('/') && i < bytes.len() && bytes[i] == b'>' {
                    self_closing = true;
                    decode_entities_with_mode(&raw_val[..raw_val.len() - 1], true)
                } else {
                    decode_entities_with_mode(raw_val, true)
                }
            }
        } else {
            String::new()
        };

        if !name.is_empty() && !attrs.iter().any(|(k, _)| k == &name) {
            attrs.push((name, val));
        }
    }

    eof.then_some((tag, attrs, self_closing, bytes.len()))
}

fn trailing_incomplete_entity_pos(s: &str) -> usize {
    let bytes = s.as_bytes();
    let search_start = bytes.len().saturating_sub(34);
    for i in (search_start..bytes.len()).rev() {
        if bytes[i] == b'&' {
            let tail = &bytes[i + 1..];
            if tail.is_empty()
                || tail
                    .iter()
                    .all(|&b| b.is_ascii_alphanumeric() || b == b'#')
            {
                return i;
            }
            break;
        }
        if bytes[i] == b';' || bytes[i].is_ascii_whitespace() {
            break;
        }
    }
    bytes.len()
}

fn append_text_coalesced(doc: &mut Document, parent: NodeId, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(&last) = doc.nodes[parent.0].children.last() {
        if let NodeKind::Text(ref mut existing) = doc.nodes[last.0].kind {
            existing.push_str(text);
            return;
        }
    }
    let tid = doc.create_text(text);
    doc.append_child(parent, tid);
}

fn insert_text_before_coalesced(
    doc: &mut Document,
    parent: NodeId,
    ref_child: Option<NodeId>,
    text: &str,
) {
    if text.is_empty() {
        return;
    }
    let prev_node = match ref_child {
        Some(rc) => doc.nodes[parent.0]
            .children
            .iter()
            .position(|&c| c == rc)
            .and_then(|pos| pos.checked_sub(1).map(|p| doc.nodes[parent.0].children[p])),
        None => doc.nodes[parent.0].children.last().copied(),
    };
    if let Some(prev) = prev_node {
        if let NodeKind::Text(ref mut existing) = doc.nodes[prev.0].kind {
            existing.push_str(text);
            return;
        }
    }
    let tid = doc.create_text(text);
    doc.insert_before(parent, tid, ref_child);
}

fn create_elem(
    doc: &mut Document,
    ns: Option<&str>,
    tag: &str,
    mut attrs: Vec<(String, String)>,
) -> NodeId {
    match ns {
        Some(SVG_NS) => {
            let adj_tag = svg_tag_name(tag);
            for (k, _) in &mut attrs {
                let adj = svg_attr_name(k);
                if adj != k.as_str() {
                    *k = adj.to_string();
                }
            }
            let id = doc.create_element_ns(Some(SVG_NS), adj_tag);
            for (k, v) in attrs {
                doc.set_attr(id, &k, &v);
            }
            id
        }
        Some(MATHML_NS) => {
            for (k, _) in &mut attrs {
                if k == "definitionurl" {
                    *k = "definitionURL".to_string();
                }
            }
            let id = doc.create_element_ns(Some(MATHML_NS), tag);
            for (k, v) in attrs {
                doc.set_attr(id, &k, &v);
            }
            id
        }
        Some(other) => {
            let id = doc.create_element_ns(Some(other), tag);
            for (k, v) in attrs {
                doc.set_attr(id, &k, &v);
            }
            id
        }
        None => doc.create_element(tag, attrs),
    }
}

fn finalize_declarative_shadow_template(doc: &mut Document, tmpl: NodeId) {
    let mode = doc
        .elem(tmpl)
        .and_then(|e| e.get_attr("shadowrootmode").or_else(|| e.get_attr("shadowroot")))
        .map(|v| v.trim().to_ascii_lowercase());
    let open = match mode.as_deref() {
        Some("open") => true,
        Some("closed") => false,
        _ => return,
    };
    let Some(host) = doc.parent_of(tmpl) else {
        return;
    };
    if !doc.elem(host).is_some_and(|e| e.tag != "template") {
        return;
    }
    let Some(sr) = doc.attach_shadow(host, open) else {
        return;
    };
    let children = doc.children_of(tmpl);
    for child in children {
        doc.append_child(sr, child);
    }
    doc.remove_node(tmpl);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreloadKind {
    Stylesheet,
    Script,
    Image,
    Preload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreloadHint {
    pub kind: PreloadKind,
    pub url: String,
    pub as_type: Option<String>,
    pub media: Option<String>,
}

#[derive(Clone, Debug)]
enum ScannerMode {
    Data,
    SkipUntil(String),
}

pub struct PreloadScanner {
    buf: String,
    base_href: Option<String>,
    mode: ScannerMode,
    skip_depth: usize,
    skip_tag: String,
}

impl Default for PreloadScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl PreloadScanner {
    pub fn new() -> Self {
        Self {
            buf: String::new(),
            base_href: None,
            mode: ScannerMode::Data,
            skip_depth: 0,
            skip_tag: String::new(),
        }
    }

    pub fn base_href(&self) -> Option<&str> {
        self.base_href.as_deref()
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<PreloadHint> {
        let mut out = Vec::new();
        if chunk.is_empty() {
            return out;
        }
        self.buf.push_str(chunk);
        self.scan(false, &mut out);
        out
    }

    pub fn finish(&mut self) -> Vec<PreloadHint> {
        let mut out = Vec::new();
        self.scan(true, &mut out);
        self.buf.clear();
        out
    }

    fn scan(&mut self, eof: bool, out: &mut Vec<PreloadHint>) {
        loop {
            if self.buf.is_empty() {
                break;
            }
            if let ScannerMode::SkipUntil(ref tag) = self.mode.clone() {
                match scan_raw_close(&self.buf, tag, eof) {
                    RawCloseScan::Found { after_gt, .. } => {
                        self.buf.drain(..after_gt);
                        self.mode = ScannerMode::Data;
                        continue;
                    }
                    RawCloseScan::HoldFrom(safe_end) => {
                        if safe_end > 0 {
                            self.buf.drain(..safe_end);
                        }
                        break;
                    }
                }
            }

            let Some(lt) = self.buf.find('<') else {
                self.buf.clear();
                break;
            };
            if lt > 0 {
                self.buf.drain(..lt);
            }
            let bytes = self.buf.as_bytes();
            if bytes.len() == 1 {
                if eof {
                    self.buf.clear();
                }
                break;
            }
            if bytes[1] == b'!' {
                if self.buf.len() < 4 && "<!--".starts_with(&self.buf) {
                    if eof {
                        self.buf.clear();
                    }
                    break;
                }
                if self.buf.starts_with("<!--") {
                    if let Some((_, after_gt)) = find_comment_end(&self.buf[4..]) {
                        self.buf.drain(..4 + after_gt);
                        continue;
                    }
                    if eof {
                        self.buf.clear();
                    }
                    break;
                }
                if let Some(gt) = self.buf[2..].find('>') {
                    self.buf.drain(..2 + gt + 1);
                    continue;
                }
                if eof {
                    self.buf.clear();
                }
                break;
            }
            if bytes[1] == b'/' {
                if let Some(gt) = self.buf[2..].find('>') {
                    let end_tag = parse_end_tag_name(&self.buf[2..2 + gt]);
                    self.buf.drain(..2 + gt + 1);
                    if self.skip_depth > 0 && end_tag == self.skip_tag {
                        self.skip_depth -= 1;
                    }
                    continue;
                }
                if eof {
                    self.buf.clear();
                }
                break;
            }
            if !bytes[1].is_ascii_alphabetic() {
                self.buf.drain(..1);
                continue;
            }
            let Some((tag, attrs, self_closing, consumed)) = parse_start_tag(&self.buf, eof) else {
                break;
            };
            self.buf.drain(..consumed);

            if self.skip_depth > 0 {
                if !self_closing && tag == self.skip_tag {
                    self.skip_depth += 1;
                }
                continue;
            }
            if !self_closing && matches!(tag.as_str(), "template" | "noscript") {
                self.skip_depth = 1;
                self.skip_tag = tag;
                continue;
            }
            if matches!(tag.as_str(), "style" | "textarea" | "title" | "xmp") {
                self.mode = ScannerMode::SkipUntil(tag);
                continue;
            }
            if tag == "script" {
                if let Some(src) = attrs
                    .iter()
                    .find(|(k, _)| k == "src")
                    .map(|(_, v)| v.trim())
                    .filter(|v| !v.is_empty())
                {
                    out.push(PreloadHint {
                        kind: PreloadKind::Script,
                        url: src.to_string(),
                        as_type: None,
                        media: None,
                    });
                }
                self.mode = ScannerMode::SkipUntil("script".to_string());
                continue;
            }
            if tag == "base" && self.base_href.is_none() {
                if let Some(href) = attrs
                    .iter()
                    .find(|(k, _)| k == "href")
                    .map(|(_, v)| v.trim())
                    .filter(|v| !v.is_empty())
                {
                    self.base_href = Some(href.to_string());
                }
            } else if tag == "link" {
                let disabled = attrs.iter().any(|(k, _)| k == "disabled");
                if disabled {
                    continue;
                }
                let rel = attrs
                    .iter()
                    .find(|(k, _)| k == "rel")
                    .map(|(_, v)| v.to_ascii_lowercase())
                    .unwrap_or_default();
                let href = attrs
                    .iter()
                    .find(|(k, _)| k == "href")
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default();
                if href.is_empty() {
                    continue;
                }
                let media = attrs
                    .iter()
                    .find(|(k, _)| k == "media")
                    .map(|(_, v)| v.trim().to_string())
                    .filter(|v| !v.is_empty());
                let rel_tokens: Vec<&str> = rel.split_whitespace().collect();
                if rel_tokens.contains(&"stylesheet") && !rel_tokens.contains(&"alternate") {
                    let is_print_only = media
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("print") || m.eq_ignore_ascii_case("speech"));
                    if !is_print_only {
                        out.push(PreloadHint {
                            kind: PreloadKind::Stylesheet,
                            url: href,
                            as_type: None,
                            media,
                        });
                    }
                } else if rel_tokens.contains(&"preload") {
                    let as_type = attrs
                        .iter()
                        .find(|(k, _)| k == "as")
                        .map(|(_, v)| v.trim().to_ascii_lowercase())
                        .filter(|v| !v.is_empty());
                    out.push(PreloadHint {
                        kind: PreloadKind::Preload,
                        url: href,
                        as_type,
                        media,
                    });
                }
            } else if tag == "img" {
                if let Some(src) = attrs
                    .iter()
                    .find(|(k, _)| k == "src")
                    .map(|(_, v)| v.trim())
                    .filter(|v| !v.is_empty())
                {
                    out.push(PreloadHint {
                        kind: PreloadKind::Image,
                        url: src.to_string(),
                        as_type: None,
                        media: None,
                    });
                }
            }
        }
    }
}

fn decode_entities_with_mode(s: &str, in_attr: bool) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel) = s[i + 1..].find(';') {
                if rel > 0 && rel <= 32 {
                    let ent = &s[i + 1..i + 1 + rel];
                    if let Some(decoded) = resolve_entity(ent) {
                        out.push_str(&decoded);
                        i += rel + 2;
                        continue;
                    }
                }
            }
            let legacy: [(&str, &str); 10] = [
                ("nbsp", "\u{00A0}"),
                ("amp", "&"),
                ("lt", "<"),
                ("gt", ">"),
                ("quot", "\""),
                ("copy", "\u{00A9}"),
                ("reg", "\u{00AE}"),
                ("trade", "\u{2122}"),
                ("mdash", "\u{2014}"),
                ("ndash", "\u{2013}"),
            ];
            let mut matched_legacy = false;
            for (name, rep) in legacy {
                let end = i + 1 + name.len();
                if end <= bytes.len() && bytes[i + 1..end].eq_ignore_ascii_case(name.as_bytes()) {
                    let next = bytes.get(end).copied();
                    let blocked = if in_attr {
                        next.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'=')
                    } else {
                        next.is_some_and(|b| b.is_ascii_alphanumeric())
                    };
                    if !blocked {
                        out.push_str(rep);
                        i = end;
                        matched_legacy = true;
                        break;
                    }
                }
            }
            if matched_legacy {
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
pub fn decode_entities(s: &str) -> String {
    decode_entities_with_mode(s, false)
}

fn numeric_entity_char(code: u32) -> Option<char> {
    if code == 0 {
        return Some('\u{FFFD}');
    }
    let mapped = match code {
        128 => 0x20AC,
        130 => 0x201A,
        131 => 0x0192,
        132 => 0x201E,
        133 => 0x2026,
        134 => 0x2020,
        135 => 0x2021,
        136 => 0x02C6,
        137 => 0x2030,
        138 => 0x0160,
        139 => 0x2039,
        140 => 0x0152,
        142 => 0x017D,
        145 => 0x2018,
        146 => 0x2019,
        147 => 0x201C,
        148 => 0x201D,
        149 => 0x2022,
        150 => 0x2013,
        151 => 0x2014,
        152 => 0x02DC,
        153 => 0x2122,
        154 => 0x0161,
        155 => 0x203A,
        156 => 0x0153,
        158 => 0x017E,
        159 => 0x0178,
        other => other,
    };
    char::from_u32(mapped)
}

fn resolve_entity(ent: &str) -> Option<String> {
    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return numeric_entity_char(code).map(|c| c.to_string());
    }
    if let Some(dec) = ent.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return numeric_entity_char(code).map(|c| c.to_string());
    }
    if let Some(s) = lookup_named_entity(ent) {
        return Some(s.to_string());
    }
    let low = ent.to_ascii_lowercase();
    let legacy = matches!(
        low.as_str(),
        "amp"
            | "lt"
            | "gt"
            | "quot"
            | "apos"
            | "nbsp"
            | "copy"
            | "reg"
            | "trade"
            | "cent"
            | "pound"
            | "yen"
            | "euro"
            | "sect"
            | "para"
            | "deg"
            | "plusmn"
            | "times"
            | "divide"
            | "middot"
            | "micro"
            | "iexcl"
            | "iquest"
            | "laquo"
            | "raquo"
            | "not"
            | "shy"
            | "macr"
            | "uml"
            | "acute"
            | "cedil"
            | "ordf"
            | "ordm"
            | "sup1"
            | "sup2"
            | "sup3"
            | "frac14"
            | "frac12"
            | "frac34"
            | "brvbar"
            | "curren"
    );
    if legacy && low != ent {
        return lookup_named_entity(&low).map(str::to_string);
    }
    None
}

fn lookup_named_entity(ent: &str) -> Option<&'static str> {
    let s = match ent {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "shy" => "\u{00AD}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "zwnj" => "\u{200C}",
        "zwj" => "\u{200D}",
        "lrm" => "\u{200E}",
        "rlm" => "\u{200F}",
        "iexcl" => "\u{00A1}",
        "cent" => "\u{00A2}",
        "pound" => "\u{00A3}",
        "curren" => "\u{00A4}",
        "yen" => "\u{00A5}",
        "brvbar" => "\u{00A6}",
        "sect" => "\u{00A7}",
        "uml" => "\u{00A8}",
        "copy" => "\u{00A9}",
        "ordf" => "\u{00AA}",
        "laquo" => "\u{00AB}",
        "not" => "\u{00AC}",
        "reg" => "\u{00AE}",
        "macr" => "\u{00AF}",
        "deg" => "\u{00B0}",
        "plusmn" => "\u{00B1}",
        "sup2" => "\u{00B2}",
        "sup3" => "\u{00B3}",
        "acute" => "\u{00B4}",
        "micro" => "\u{00B5}",
        "para" => "\u{00B6}",
        "middot" => "\u{00B7}",
        "cedil" => "\u{00B8}",
        "sup1" => "\u{00B9}",
        "ordm" => "\u{00BA}",
        "raquo" => "\u{00BB}",
        "frac14" => "\u{00BC}",
        "frac12" => "\u{00BD}",
        "frac34" => "\u{00BE}",
        "iquest" => "\u{00BF}",
        "Agrave" => "\u{00C0}",
        "Aacute" => "\u{00C1}",
        "Acirc" => "\u{00C2}",
        "Atilde" => "\u{00C3}",
        "Auml" => "\u{00C4}",
        "Aring" => "\u{00C5}",
        "AElig" => "\u{00C6}",
        "Ccedil" => "\u{00C7}",
        "Egrave" => "\u{00C8}",
        "Eacute" => "\u{00C9}",
        "Ecirc" => "\u{00CA}",
        "Euml" => "\u{00CB}",
        "Igrave" => "\u{00CC}",
        "Iacute" => "\u{00CD}",
        "Icirc" => "\u{00CE}",
        "Iuml" => "\u{00CF}",
        "ETH" => "\u{00D0}",
        "Ntilde" => "\u{00D1}",
        "Ograve" => "\u{00D2}",
        "Oacute" => "\u{00D3}",
        "Ocirc" => "\u{00D4}",
        "Otilde" => "\u{00D5}",
        "Ouml" => "\u{00D6}",
        "times" => "\u{00D7}",
        "Oslash" => "\u{00D8}",
        "Ugrave" => "\u{00D9}",
        "Uacute" => "\u{00DA}",
        "Ucirc" => "\u{00DB}",
        "Uuml" => "\u{00DC}",
        "Yacute" => "\u{00DD}",
        "THORN" => "\u{00DE}",
        "szlig" => "\u{00DF}",
        "agrave" => "\u{00E0}",
        "aacute" => "\u{00E1}",
        "acirc" => "\u{00E2}",
        "atilde" => "\u{00E3}",
        "auml" => "\u{00E4}",
        "aring" => "\u{00E5}",
        "aelig" => "\u{00E6}",
        "ccedil" => "\u{00E7}",
        "egrave" => "\u{00E8}",
        "eacute" => "\u{00E9}",
        "ecirc" => "\u{00EA}",
        "euml" => "\u{00EB}",
        "igrave" => "\u{00EC}",
        "iacute" => "\u{00ED}",
        "icirc" => "\u{00EE}",
        "iuml" => "\u{00EF}",
        "eth" => "\u{00F0}",
        "ntilde" => "\u{00F1}",
        "ograve" => "\u{00F2}",
        "oacute" => "\u{00F3}",
        "ocirc" => "\u{00F4}",
        "otilde" => "\u{00F5}",
        "ouml" => "\u{00F6}",
        "divide" => "\u{00F7}",
        "oslash" => "\u{00F8}",
        "ugrave" => "\u{00F9}",
        "uacute" => "\u{00FA}",
        "ucirc" => "\u{00FB}",
        "uuml" => "\u{00FC}",
        "yacute" => "\u{00FD}",
        "thorn" => "\u{00FE}",
        "yuml" => "\u{00FF}",
        "Abreve" => "\u{0102}",
        "abreve" => "\u{0103}",
        "Dstrok" => "\u{0110}",
        "dstrok" => "\u{0111}",
        "OElig" => "\u{0152}",
        "oelig" => "\u{0153}",
        "Scaron" => "\u{0160}",
        "scaron" => "\u{0161}",
        "Yuml" => "\u{0178}",
        "fnof" => "\u{0192}",
        "circ" => "\u{02C6}",
        "tilde" => "\u{02DC}",
        "Alpha" => "\u{0391}",
        "Beta" => "\u{0392}",
        "Gamma" => "\u{0393}",
        "Delta" => "\u{0394}",
        "Epsilon" => "\u{0395}",
        "Zeta" => "\u{0396}",
        "Eta" => "\u{0397}",
        "Theta" => "\u{0398}",
        "Iota" => "\u{0399}",
        "Kappa" => "\u{039A}",
        "Lambda" => "\u{039B}",
        "Mu" => "\u{039C}",
        "Nu" => "\u{039D}",
        "Xi" => "\u{039E}",
        "Omicron" => "\u{039F}",
        "Pi" => "\u{03A0}",
        "Rho" => "\u{03A1}",
        "Sigma" => "\u{03A3}",
        "Tau" => "\u{03A4}",
        "Upsilon" => "\u{03A5}",
        "Phi" => "\u{03A6}",
        "Chi" => "\u{03A7}",
        "Psi" => "\u{03A8}",
        "Omega" => "\u{03A9}",
        "alpha" => "\u{03B1}",
        "beta" => "\u{03B2}",
        "gamma" => "\u{03B3}",
        "delta" => "\u{03B4}",
        "epsilon" => "\u{03B5}",
        "zeta" => "\u{03B6}",
        "eta" => "\u{03B7}",
        "theta" => "\u{03B8}",
        "iota" => "\u{03B9}",
        "kappa" => "\u{03BA}",
        "lambda" => "\u{03BB}",
        "mu" => "\u{03BC}",
        "nu" => "\u{03BD}",
        "xi" => "\u{03BE}",
        "omicron" => "\u{03BF}",
        "pi" => "\u{03C0}",
        "rho" => "\u{03C1}",
        "sigmaf" => "\u{03C2}",
        "sigma" => "\u{03C3}",
        "tau" => "\u{03C4}",
        "upsilon" => "\u{03C5}",
        "phi" => "\u{03C6}",
        "chi" => "\u{03C7}",
        "psi" => "\u{03C8}",
        "omega" => "\u{03C9}",
        "thetasym" => "\u{03D1}",
        "upsih" => "\u{03D2}",
        "piv" => "\u{03D6}",
        "ndash" => "\u{2013}",
        "mdash" => "\u{2014}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "sbquo" => "\u{201A}",
        "ldquo" => "\u{201C}",
        "rdquo" => "\u{201D}",
        "bdquo" => "\u{201E}",
        "dagger" => "\u{2020}",
        "Dagger" => "\u{2021}",
        "bull" => "\u{2022}",
        "hellip" => "\u{2026}",
        "permil" => "\u{2030}",
        "prime" => "\u{2032}",
        "Prime" => "\u{2033}",
        "lsaquo" => "\u{2039}",
        "rsaquo" => "\u{203A}",
        "oline" => "\u{203E}",
        "frasl" => "\u{2044}",
        "euro" => "\u{20AC}",
        "image" => "\u{2111}",
        "weierp" => "\u{2118}",
        "real" => "\u{211C}",
        "trade" => "\u{2122}",
        "alefsym" => "\u{2135}",
        "larr" => "\u{2190}",
        "uarr" => "\u{2191}",
        "rarr" => "\u{2192}",
        "darr" => "\u{2193}",
        "harr" => "\u{2194}",
        "crarr" => "\u{21B5}",
        "lArr" => "\u{21D0}",
        "uArr" => "\u{21D1}",
        "rArr" => "\u{21D2}",
        "dArr" => "\u{21D3}",
        "hArr" => "\u{21D4}",
        "forall" => "\u{2200}",
        "part" => "\u{2202}",
        "exist" => "\u{2203}",
        "empty" => "\u{2205}",
        "nabla" => "\u{2207}",
        "isin" => "\u{2208}",
        "notin" => "\u{2209}",
        "ni" => "\u{220B}",
        "prod" => "\u{220F}",
        "sum" => "\u{2211}",
        "minus" => "\u{2212}",
        "lowast" => "\u{2217}",
        "radic" => "\u{221A}",
        "prop" => "\u{221D}",
        "infin" => "\u{221E}",
        "ang" => "\u{2220}",
        "and" => "\u{2227}",
        "or" => "\u{2228}",
        "cap" => "\u{2229}",
        "cup" => "\u{222A}",
        "int" => "\u{222B}",
        "there4" => "\u{2234}",
        "sim" => "\u{223C}",
        "cong" => "\u{2245}",
        "asymp" => "\u{2248}",
        "ne" => "\u{2260}",
        "equiv" => "\u{2261}",
        "le" => "\u{2264}",
        "ge" => "\u{2265}",
        "sub" => "\u{2282}",
        "sup" => "\u{2283}",
        "nsub" => "\u{2284}",
        "sube" => "\u{2286}",
        "supe" => "\u{2287}",
        "oplus" => "\u{2295}",
        "otimes" => "\u{2297}",
        "perp" => "\u{22A5}",
        "sdot" => "\u{22C5}",
        "lceil" => "\u{2308}",
        "rceil" => "\u{2309}",
        "lfloor" => "\u{230A}",
        "rfloor" => "\u{230B}",
        "lang" => "\u{2329}",
        "rang" => "\u{232A}",
        "loz" => "\u{25CA}",
        "spades" => "\u{2660}",
        "clubs" => "\u{2663}",
        "hearts" => "\u{2665}",
        "diams" => "\u{2666}",
        _ => return None,
    };
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entities_void_and_raw_text() {
        let doc = parse_html(
            "<!doctype html><html><head><title>A &amp; B</title>\
            <style>p > a { color: red; }</style></head>\
            <body><p>One<p>Two<br><img src='a.png' alt=\"x &quot;y&quot;\">\
            <script>if (a < b) { console.log('</div>'); }</script></body></html>",
        );
        assert_eq!(doc.title(), "A & B");
        assert_eq!(doc.inline_styles(), vec!["p > a { color: red; }"]);
        assert_eq!(doc.query_selector_all(doc.root, "p").len(), 2);
        let img = doc.query_selector(doc.root, "img").unwrap();
        assert_eq!(doc.get_attr(img, "alt"), Some("x \"y\""));
        let sc = doc.query_selector(doc.root, "script").unwrap();
        assert!(doc.text_content(sc).contains("a < b"));
    }

    #[test]
    fn auto_closes_lists_and_tables() {
        let doc = parse_html("<ul><li>1<li>2<li>3</ul><table><tr><td>A<td>B<tr><td>C</table>");
        assert_eq!(doc.query_selector_all(doc.root, "li").len(), 3);
        assert_eq!(doc.query_selector_all(doc.root, "tr").len(), 2);
        assert_eq!(doc.query_selector_all(doc.root, "td").len(), 3);
        assert_eq!(decode_entities("&#65;&#x42;&copy;"), "AB©");
    }

    #[test]
    fn empty_comments_nested_tr_unquoted_self_close_and_entities() {
        let doc = parse_html("<!--><!---><p>OK</p>");
        assert_eq!(doc.query_selector_all(doc.root, "p").len(), 1);
        assert_eq!(doc.text_content(doc.root), "OK");

        let tbl = parse_html("<table><tr><td><b>A<tr><td><i>B</table><ul><li><span>1<li>2</ul>");
        assert_eq!(tbl.query_selector_all(tbl.root, "tr").len(), 2);
        assert_eq!(tbl.query_selector_all(tbl.root, "td").len(), 2);
        assert_eq!(tbl.query_selector_all(tbl.root, "li").len(), 2);
        let trs = tbl.query_selector_all(tbl.root, "tr");
        assert_eq!(tbl.parent_of(trs[1]), tbl.parent_of(trs[0]));

        let img = parse_html("<img src=foo/bar.png/>");
        let el = img.query_selector(img.root, "img").unwrap();
        assert_eq!(img.get_attr(el, "src"), Some("foo/bar.png"));

        let raw = parse_html("<STYLE>a{color:red}</STYLE><p>Z</p>");
        assert_eq!(raw.inline_styles(), vec!["a{color:red}"]);
        assert_eq!(raw.query_selector_all(raw.root, "p").len(), 1);

        assert_eq!(decode_entities("&#0;&#128;&#151;"), "\u{FFFD}€—");
        assert_eq!(
            decode_entities("&eacute;&egrave;&aacute;&oacute;&uacute;&uuml;&ouml;&auml;&ntilde;&ccedil;"),
            "éèáóúüöäñç"
        );
        assert_eq!(decode_entities("&ensp;&emsp;&thinsp;&le;&ge;&ne;&infin;&frac12;&harr;&lsaquo;&rsaquo;&micro;&para;&sect;&minus;"), "\u{2002}\u{2003}\u{2009}≤≥≠∞½↔‹›µ¶§−");
    }

    #[test]
    fn extended_entities_foreign_self_close_and_cdata() {
        assert_eq!(decode_entities("&mdash;&euro;&AMP;&rarr;&LT;&GT;&QUOT;&NBSP;"), "—€&→<>\"\u{00A0}");
        assert_eq!(decode_entities("&Delta;&delta;&Sigma;&sigma;&Omega;&omega;"), "ΔδΣσΩω");

        let d = parse_html("<div id='a'><span id='s'/><b>inside</b></div>");
        let s = d.get_element_by_id("s").unwrap();
        assert_eq!(d.query_selector_all(s, "b").len(), 1);

        let sc = parse_html("<script src='x.js'/><p id='after'>ok</p>");
        assert_eq!(sc.query_selector_all(sc.root, "p").len(), 0);

        let svg = parse_html("<svg><path d='M0 0'/><circle r='2'/></svg><p>next</p>");
        let svg_el = svg.query_selector(svg.root, "svg").unwrap();
        assert!(svg.query_selector(svg_el, "circle").is_some());
        assert_eq!(svg.parent_of(svg.query_selector(svg_el, "circle").unwrap()), Some(svg_el));
        assert!(svg.query_selector(svg_el, "p").is_none());

        let cd = parse_html("<p>A<![CDATA[a > b]]>B</p>");
        assert_eq!(cd.text_content(cd.root), "AB");
        let scd = parse_html("<svg><text><![CDATA[a > b]]></text></svg>");
        assert_eq!(scd.text_content(scd.root), "a > b");
    }

    #[test]
    fn implicit_tbody_and_nested_p_auto_closing() {
        let tbl = parse_html("<table><tr><td>A</td></tr></table>");
        let table = tbl.query_selector(tbl.root, "table").unwrap();
        let tbody = tbl.query_selector(tbl.root, "tbody").unwrap();
        let tr = tbl.query_selector(tbl.root, "tr").unwrap();
        let td = tbl.query_selector(tbl.root, "td").unwrap();
        assert_eq!(tbl.parent_of(tbody), Some(table));
        assert_eq!(tbl.parent_of(tr), Some(tbody));
        assert_eq!(tbl.parent_of(td), Some(tr));
        assert_eq!(tbl.text_content(td), "A");

        let explicit = parse_html("<table><thead><tr><th>H</th></tr></thead><tr><td>B</td></tr><tfoot><tr><td>F</td></tr></tfoot></table>");
        let ex_table = explicit.query_selector(explicit.root, "table").unwrap();
        let ex_thead = explicit.query_selector(explicit.root, "thead").unwrap();
        let ex_tbody = explicit.query_selector(explicit.root, "tbody").unwrap();
        let ex_tfoot = explicit.query_selector(explicit.root, "tfoot").unwrap();
        assert_eq!(explicit.parent_of(ex_thead), Some(ex_table));
        assert_eq!(explicit.parent_of(ex_tbody), Some(ex_table));
        assert_eq!(explicit.parent_of(ex_tfoot), Some(ex_table));
        assert_eq!(explicit.query_selector_all(ex_table, "tbody").len(), 1);

        let p_div = parse_html("<p><b>Hello<div>World</div>");
        let p = p_div.query_selector(p_div.root, "p").unwrap();
        let b = p_div.query_selector(p_div.root, "b").unwrap();
        let div = p_div.query_selector(p_div.root, "div").unwrap();
        assert_eq!(p_div.parent_of(b), Some(p));
        assert_eq!(p_div.parent_of(div), Some(p_div.root));
        assert!(p_div.query_selector(p, "div").is_none());
        assert_eq!(p_div.text_content(div), "World");

        let html5_p = parse_html("<p><span>A<details><summary>S</summary></details><p>B<figure><figcaption>C</figcaption></figure><p>D<search>E</search><p>F<dl><dt>T<dd>V</dl>");
        assert_eq!(html5_p.query_selector_all(html5_p.root, "p").len(), 4);
        for p_id in html5_p.query_selector_all(html5_p.root, "p") {
            assert!(html5_p.query_selector(p_id, "details").is_none());
            assert!(html5_p.query_selector(p_id, "figure").is_none());
            assert!(html5_p.query_selector(p_id, "search").is_none());
            assert!(html5_p.query_selector(p_id, "dl").is_none());
        }

        let scoped = parse_html("<p><button><b>Hi<div>Inside</div></b></button>Tail</p>");
        let sp = scoped.query_selector(scoped.root, "p").unwrap();
        let sbtn = scoped.query_selector(scoped.root, "button").unwrap();
        let sdiv = scoped.query_selector(scoped.root, "div").unwrap();
        assert_eq!(scoped.parent_of(sbtn), Some(sp));
        assert!(scoped.query_selector(sbtn, "div") == Some(sdiv));
        assert!(scoped.text_content(sp).contains("Tail"));
    }

    #[test]
    fn nested_table_and_list_boundaries_and_dom_depth_cap() {
        let doc = parse_html("<table><tr><td><table><td>inner</td></table></td></tr></table>");
        let tables = doc.query_selector_all(doc.root, "table");
        assert_eq!(tables.len(), 2);
        let tds = doc.query_selector_all(doc.root, "td");
        assert_eq!(tds.len(), 2);
        let outer_tr = doc.query_selector(tables[0], "tr").unwrap();
        let outer_td = tds[0];
        let inner_table = tables[1];
        let inner_td = tds[1];
        assert_eq!(doc.parent_of(outer_td), Some(outer_tr));
        assert_eq!(doc.parent_of(inner_table), Some(outer_td));
        let inner_tr = doc.parent_of(inner_td).unwrap();
        assert_eq!(doc.elem(inner_tr).map(|e| e.tag.as_str()), Some("tr"));
        let inner_tbody = doc.parent_of(inner_tr).unwrap();
        assert_eq!(doc.elem(inner_tbody).map(|e| e.tag.as_str()), Some("tbody"));
        assert_eq!(doc.parent_of(inner_tbody), Some(inner_table));
        assert_eq!(doc.text_content(inner_td), "inner");

        let list_doc = parse_html("<ul><li><table><li>inside</li></table></li></ul>");
        let lis = list_doc.query_selector_all(list_doc.root, "li");
        assert_eq!(lis.len(), 2);
        let inner_tbl = list_doc.query_selector(list_doc.root, "table").unwrap();
        assert_eq!(list_doc.parent_of(inner_tbl), Some(lis[0]));
        assert_eq!(list_doc.parent_of(lis[1]), Some(lis[0]));
        let ch = list_doc.children_of(lis[0]);
        let pos_li1 = ch.iter().position(|&c| c == lis[1]).unwrap();
        let pos_tbl = ch.iter().position(|&c| c == inner_tbl).unwrap();
        assert!(pos_li1 < pos_tbl, "fostered li must precede table");

        let tmpl_doc = parse_html("<table><tr><td><template><td>t</td></template></td></tr></table>");
        let tmpl = tmpl_doc.query_selector(tmpl_doc.root, "template").unwrap();
        let outer_tds = tmpl_doc.query_selector_all(tmpl_doc.root, "td");
        assert_eq!(outer_tds.len(), 1);
        assert_eq!(tmpl_doc.nodes[tmpl.0].children.len(), 1);
        let inner_tmpl_td = tmpl_doc.nodes[tmpl.0].children[0];
        assert_eq!(tmpl_doc.elem(inner_tmpl_td).map(|e| e.tag.as_str()), Some("td"));
        assert_eq!(tmpl_doc.parent_of(inner_tmpl_td), Some(tmpl));

        let deep_html = format!("{}leaf{}", "<div>".repeat(600), "</div>".repeat(600));
        let deep_doc = parse_html(&deep_html);
        let divs = deep_doc.query_selector_all(deep_doc.root, "div");
        assert_eq!(divs.len(), 600);
        let mut max_depth = 0usize;
        for id in divs {
            let mut depth = 0usize;
            let mut cur = id;
            while let Some(p) = deep_doc.parent_of(cur) {
                depth += 1;
                cur = p;
            }
            if depth > max_depth {
                max_depth = depth;
            }
        }
        assert!(max_depth <= MAX_DOM_DEPTH);
        assert_eq!(deep_doc.text_content(deep_doc.root), "leaf");
    }

    #[test]
    fn wave1a_close_tag_scope_guard_template_svg_math() {
        let tmpl_doc = parse_html(
            "<div id='outer'><template id='t'><span></div></template><p id='after'>OK</p></div>",
        );
        let outer = tmpl_doc.get_element_by_id("outer").unwrap();
        let after = tmpl_doc.get_element_by_id("after").unwrap();
        assert_eq!(tmpl_doc.parent_of(after), Some(outer));
        assert_eq!(tmpl_doc.text_content(after), "OK");

        let svg_doc = parse_html(
            "<section id='s'><svg id='g'><g></section></svg><p id='tail'>Tail</p></section>",
        );
        let sec = svg_doc.get_element_by_id("s").unwrap();
        let tail = svg_doc.get_element_by_id("tail").unwrap();
        assert_eq!(svg_doc.parent_of(tail), Some(sec));

        let math_doc = parse_html(
            "<article id='a'><math><mrow></article></math><span id='end'>End</span></article>",
        );
        let art = math_doc.get_element_by_id("a").unwrap();
        let end = math_doc.get_element_by_id("end").unwrap();
        assert_eq!(math_doc.parent_of(end), Some(art));

        let nested = parse_html(
            "<div id='w'><template><template></div></template></template><b id='b'>B</b></div>",
        );
        let w = nested.get_element_by_id("w").unwrap();
        let b = nested.get_element_by_id("b").unwrap();
        assert_eq!(nested.parent_of(b), Some(w));
    }

    #[test]
    fn streaming_chunk_equivalence() {
        let src = "<!doctype html><html><head><title>A &amp; B</title></head>\
            <body><!-- split comment --><div class=\"box\" data-x='1 &lt; 2'>\
            <p>Hello &nbsp; World &mdash; <b>bold <i>italic</b> still</i></p>\
            <table><tr><td>Cell</td></tr></table>\
            <svg viewbox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"/></svg>\
            <script>var x = '<!-- </script> -->'; var y = 1 < 2;</script>\
            </div></body></html>";
        let full = parse_html(src).inner_html(NodeId(0));
        for step in [1usize, 7, 37] {
            let mut p = HtmlStreamParser::new();
            let mut idx = 0;
            while idx < src.len() {
                let mut end = (idx + step).min(src.len());
                while end < src.len() && !src.is_char_boundary(end) {
                    end += 1;
                }
                p.feed(&src[idx..end]);
                idx = end;
            }
            let streamed = p.finish().inner_html(NodeId(0));
            assert_eq!(streamed, full, "chunk size {step} diverged from full parse");
        }
    }

    #[test]
    fn preload_scanner_extracts_resources_across_chunk_boundaries() {
        let src = "<head><base href=\"https://ex.test/app/\">\
            <!-- <link rel=\"stylesheet\" href=\"ignored-comment.css\"> -->\
            <link rel=\"stylesheet\" href=\"main.css\">\
            <link rel=\"stylesheet\" href=\"print.css\" media=\"print\">\
            <link rel=\"preload\" href=\"hero.webp\" as=\"image\">\
            <script src=\"app.js\">var x = '<img src=\"ignored-script.png\">';</script>\
            <template><img src=\"ignored-tmpl.png\"></template>\
            </head><body><img src=\"pic.png\"></body>";
        let mut scanner = PreloadScanner::new();
        let mut hints = Vec::new();
        for chunk in src.as_bytes().chunks(9) {
            hints.extend(scanner.feed(std::str::from_utf8(chunk).unwrap()));
        }
        hints.extend(scanner.finish());
        assert_eq!(scanner.base_href(), Some("https://ex.test/app/"));
        let urls: Vec<(&str, PreloadKind)> = hints.iter().map(|h| (h.url.as_str(), h.kind)).collect();
        assert_eq!(
            urls,
            vec![
                ("main.css", PreloadKind::Stylesheet),
                ("hero.webp", PreloadKind::Preload),
                ("app.js", PreloadKind::Script),
                ("pic.png", PreloadKind::Image),
            ]
        );
    }

    #[test]
    fn adoption_agency_misnested_formatting() {
        let doc = parse_html("<b><i>x</b>y</i>");
        let b = doc.query_selector(doc.root, "b").unwrap();
        assert_eq!(doc.text_content(b), "x");
        let is = doc.query_selector_all(doc.root, "i");
        assert_eq!(is.len(), 2);
        assert_eq!(doc.parent_of(is[0]), Some(b));
        assert_eq!(doc.text_content(is[0]), "x");
        assert_eq!(doc.parent_of(is[1]), Some(doc.root));
        assert_eq!(doc.text_content(is[1]), "y");

        let doc2 = parse_html("<b><p>a</b>b</p>");
        let p = doc2.query_selector(doc2.root, "p").unwrap();
        assert_eq!(doc2.parent_of(p), Some(doc2.root));
        let p_b = doc2.query_selector(p, "b").unwrap();
        assert_eq!(doc2.text_content(p_b), "a");
        assert_eq!(doc2.text_content(p), "ab");
    }

    #[test]
    fn foster_parenting_and_implicit_table_rows() {
        let doc = parse_html("<div><table><span id=\"f\">foster</span><tr><td>cell</td></tr></table></div>");
        let div = doc.query_selector(doc.root, "div").unwrap();
        let tbl = doc.query_selector(doc.root, "table").unwrap();
        let span = doc.get_element_by_id("f").unwrap();
        assert_eq!(doc.parent_of(span), Some(div));
        let kids = doc.children_of(div);
        assert!(kids.iter().position(|&c| c == span) < kids.iter().position(|&c| c == tbl));

        let doc2 = parse_html("<table><td>x</td></table>");
        let td = doc2.query_selector(doc2.root, "td").unwrap();
        let tr = doc2.parent_of(td).unwrap();
        let tbody = doc2.parent_of(tr).unwrap();
        let table = doc2.parent_of(tbody).unwrap();
        assert_eq!(doc2.elem(tr).map(|e| e.tag.as_str()), Some("tr"));
        assert_eq!(doc2.elem(tbody).map(|e| e.tag.as_str()), Some("tbody"));
        assert_eq!(doc2.elem(table).map(|e| e.tag.as_str()), Some("table"));
    }

    #[test]
    fn foreign_svg_mathml_case_adjustment_and_integration_points() {
        let doc = parse_html(
            "<svg viewbox=\"0 0 10 10\"><lineargradient gradientunits=\"userSpaceOnUse\"></lineargradient>\
             <foreignobject><div id=\"h\">ok</div></foreignobject></svg>",
        );
        let svg = doc.query_selector(doc.root, "svg").unwrap();
        assert_eq!(doc.elem(svg).unwrap().ns.as_deref(), Some(SVG_NS));
        assert_eq!(doc.get_attr(svg, "viewBox"), Some("0 0 10 10"));
        let lg = doc.children_of(svg)[0];
        assert_eq!(doc.elem(lg).unwrap().tag, "linearGradient");
        assert_eq!(doc.get_attr(lg, "gradientUnits"), Some("userSpaceOnUse"));
        let fo = doc.children_of(svg)[1];
        assert_eq!(doc.elem(fo).unwrap().tag, "foreignObject");
        let div = doc.get_element_by_id("h").unwrap();
        assert_eq!(doc.elem(div).unwrap().ns, None);
    }

    #[test]
    fn context_aware_parse_fragment_and_declarative_shadow_dom() {
        let tr_frag = parse_fragment_with_context("<td>A</td><td>B</td>", "tr", None);
        assert_eq!(tr_frag.query_selector_all(tr_frag.root, "td").len(), 2);
        assert_eq!(tr_frag.query_selector_all(tr_frag.root, "tbody").len(), 0);

        let svg_frag = parse_fragment_with_context("<lineargradient/>", "svg", Some(SVG_NS));
        let lg = svg_frag.children_of(svg_frag.root)[0];
        assert_eq!(svg_frag.elem(lg).unwrap().tag, "linearGradient");
        assert_eq!(svg_frag.elem(lg).unwrap().ns.as_deref(), Some(SVG_NS));

        let ta_frag = parse_fragment_with_context("<b>&amp;</b>", "textarea", None);
        assert_eq!(ta_frag.text_content(ta_frag.root), "<b>&</b>");

        let dsd = parse_html("<div id=\"h\"><template shadowrootmode=\"open\"><p id=\"sp\">shadow</p></template><span>light</span></div>");
        let host = dsd.get_element_by_id("h").unwrap();
        let (sr, open) = dsd.shadow_root_of(host).expect("declarative shadow root attached");
        assert!(open);
        assert_eq!(dsd.text_content(sr), "shadow");
        assert_eq!(dsd.text_content(host), "light");
    }

    #[test]
    fn phase6c_nested_declarative_shadow_dom() {
        let html = concat!(
            "<mdn-color-theme id=\"ct\">",
            "<template shadowrootmode=\"open\">",
            "<div class=\"color-theme\">",
            "<mdn-dropdown id=\"dd\">",
            "<template shadowrootmode=\"open\">",
            "<style>:host { display: inline-block; }</style>",
            "<slot name=\"button\"></slot>",
            "<slot name=\"dropdown\" hidden=\"\"></slot>",
            "</template>",
            "<button slot=\"button\">Theme</button>",
            "<div slot=\"dropdown\">OS default</div>",
            "</mdn-dropdown>",
            "</div>",
            "</template>",
            "</mdn-color-theme>"
        );
        let doc = parse_html(html);
        let ct = doc.get_element_by_id("ct").expect("outer host");
        let (outer_sr, outer_open) = doc.shadow_root_of(ct).expect("outer shadow root attached");
        assert!(outer_open);
        assert!(doc.query_selector(ct, "template").is_none());

        let dd = doc.query_selector(outer_sr, "mdn-dropdown").expect("nested host in outer shadow");
        let (inner_sr, inner_open) = doc.shadow_root_of(dd).expect("inner shadow root attached");
        assert!(inner_open);
        assert!(doc.query_selector(dd, "template").is_none());

        let hidden_slot = doc
            .query_selector(inner_sr, "slot[name=\"dropdown\"]")
            .expect("dropdown slot in inner shadow");
        assert_eq!(doc.get_attr(hidden_slot, "hidden"), Some(""));
        assert!(doc.query_selector(inner_sr, "style").is_some());
        assert_eq!(doc.element_children_of(dd).len(), 2);
    }
}
