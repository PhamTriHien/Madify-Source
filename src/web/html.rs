use crate::web::dom::{Document, NodeId};

const MAX_DOM_DEPTH: usize = 256;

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

fn is_raw_text_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "textarea" | "title")
}

pub fn parse_html(input: &str) -> Document {
    let mut doc = Document::new();
    let mut open: Vec<NodeId> = vec![doc.root];
    parse_into(input, &mut doc, &mut open);
    doc
}

pub fn parse_fragment(input: &str) -> Document {
    parse_html(input)
}

fn parse_into(src: &str, doc: &mut Document, open: &mut Vec<NodeId>) {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut text_start = 0usize;

    let flush_text = |doc: &mut Document, open: &[NodeId], start: usize, end: usize| {
        if end > start {
            let raw = &src[start..end];
            let decoded = decode_entities(raw);
            if !decoded.is_empty() {
                let parent = *open.last().unwrap_or(&doc.root);
                let tid = doc.create_text(&decoded);
                doc.append_child(parent, tid);
            }
        }
    };

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        flush_text(doc, open, text_start, i);

        if src[i..].starts_with("<!--") {
            let rest = &src[i + 4..];
            let (body, next_i) = if rest.starts_with('>') {
                ("", i + 5)
            } else if rest.starts_with("->") {
                ("", i + 6)
            } else {
                let end = rest.find("-->").map(|p| i + 4 + p).unwrap_or(src.len());
                (&src[i + 4..end], (end + 3).min(src.len()))
            };
            let parent = *open.last().unwrap_or(&doc.root);
            let cid = doc.create_comment(body);
            doc.append_child(parent, cid);
            i = next_i;
            text_start = i;
            continue;
        }

        if src[i..].starts_with("<![CDATA[") {
            let body_start = i + 9;
            let end = src[body_start..]
                .find("]]>")
                .map(|p| body_start + p)
                .unwrap_or(src.len());
            let in_foreign = open.iter().any(|&id| {
                doc.elem(id)
                    .is_some_and(|e| matches!(e.tag.as_str(), "svg" | "math"))
            });
            if in_foreign && end > body_start {
                let parent = *open.last().unwrap_or(&doc.root);
                let tid = doc.create_text(&src[body_start..end]);
                doc.append_child(parent, tid);
            }
            i = if end + 3 <= src.len() && src[end..].starts_with("]]>") {
                end + 3
            } else {
                src.len()
            };
            text_start = i;
            continue;
        }

        if src[i..].starts_with("<!") || src[i..].starts_with("<?") {
            let end = src[i..].find('>').map(|p| i + p + 1).unwrap_or(src.len());
            i = end;
            text_start = i;
            continue;
        }

        if src[i..].starts_with("</") {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let name_start = j;
            while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                j += 1;
            }
            let tag = src[name_start..j].to_ascii_lowercase();
            while j < bytes.len() && bytes[j] != b'>' {
                j += 1;
            }
            i = (j + 1).min(src.len());
            if !tag.is_empty() {
                close_tag(doc, open, &tag);
            }
            text_start = i;
            continue;
        }

        let mut j = i + 1;
        if j >= bytes.len() || !(bytes[j].is_ascii_alphabetic()) {
            let parent = *open.last().unwrap_or(&doc.root);
            let tid = doc.create_text("<");
            doc.append_child(parent, tid);
            i += 1;
            text_start = i;
            continue;
        }
        let name_start = j;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b':'))
        {
            j += 1;
        }
        let tag = src[name_start..j].to_ascii_lowercase();
        let mut attrs = Vec::new();
        let mut self_closing = false;

        loop {
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= bytes.len() {
                break;
            }
            if bytes[j] == b'>' {
                j += 1;
                break;
            }
            if bytes[j] == b'/' {
                j += 1;
                if j < bytes.len() && bytes[j] == b'>' {
                    self_closing = true;
                    j += 1;
                    break;
                }
                continue;
            }
            let attr_start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'=' | b'>' | b'/')
            {
                j += 1;
            }
            let attr_name = src[attr_start..j].to_ascii_lowercase();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut attr_val = String::new();
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
                    let q = bytes[j];
                    j += 1;
                    let vstart = j;
                    while j < bytes.len() && bytes[j] != q {
                        j += 1;
                    }
                    attr_val = decode_entities(&src[vstart..j]);
                    if j < bytes.len() {
                        j += 1;
                    }
                } else {
                    let vstart = j;
                    while j < bytes.len()
                        && !bytes[j].is_ascii_whitespace()
                        && bytes[j] != b'>'
                        && !(bytes[j] == b'/' && j + 1 < bytes.len() && bytes[j + 1] == b'>')
                    {
                        j += 1;
                    }
                    attr_val = decode_entities(&src[vstart..j]);
                }
            }
            if !attr_name.is_empty() {
                attrs.push((attr_name, attr_val));
            }
        }

        auto_close_before(doc, open, &tag);
        let parent = *open.last().unwrap_or(&doc.root);
        let node = doc.create_element(&tag, attrs);
        doc.append_child(parent, node);
        i = j;

        let in_foreign = tag == "svg"
            || tag == "math"
            || open.iter().any(|&id| {
                doc.elem(id)
                    .is_some_and(|e| matches!(e.tag.as_str(), "svg" | "math"))
            });
        let effective_self_close = self_closing && (is_void_tag(&tag) || in_foreign);

        if is_raw_text_tag(&tag) && !effective_self_close {
            let end = find_raw_text_end(bytes, i, &tag);
            let raw_body = &src[i..end];
            let content = if tag == "title" || tag == "textarea" {
                decode_entities(raw_body)
            } else {
                raw_body.to_string()
            };
            if tag == "textarea" {
                if let Some(e) = doc.elem_mut(node) {
                    e.value = content.clone();
                }
            }
            if !content.is_empty() {
                let tid = doc.create_text(&content);
                doc.append_child(node, tid);
            }
            i = src[end..].find('>').map(|p| end + p + 1).unwrap_or(src.len());
        } else if !effective_self_close && !is_void_tag(&tag) {
            if open.len() < MAX_DOM_DEPTH {
                open.push(node);
            }
        }
        text_start = i;
    }

    flush_text(doc, open, text_start, src.len());
}

fn find_raw_text_end(bytes: &[u8], start: usize, tag: &str) -> usize {
    let tb = tag.as_bytes();
    let plen = 2 + tb.len();
    let mut pos = start;
    while pos + plen <= bytes.len() {
        if bytes[pos] == b'<'
            && bytes[pos + 1] == b'/'
            && bytes[pos + 2..pos + plen].eq_ignore_ascii_case(tb)
            && bytes
                .get(pos + plen)
                .is_none_or(|b| *b == b'>' || b.is_ascii_whitespace())
        {
            return pos;
        }
        pos += 1;
    }
    bytes.len()
}

fn close_tag(doc: &Document, open: &mut Vec<NodeId>, tag: &str) {
    for pos in (0..open.len()).rev() {
        let Some(e) = doc.elem(open[pos]) else {
            continue;
        };
        if e.tag == tag {
            open.truncate(pos);
            return;
        }
        if matches!(e.tag.as_str(), "template" | "svg" | "math") {
            return;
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

fn auto_close_before(doc: &mut Document, open: &mut Vec<NodeId>, next_tag: &str) {
    match next_tag {
        "tr" => {
            if let Some(pos) = open.iter().rposition(|&id| {
                doc.elem(id)
                    .is_some_and(|e| matches!(e.tag.as_str(), "table" | "thead" | "tbody" | "tfoot"))
            }) {
                let blocked = open[pos + 1..].iter().any(|&id| {
                    doc.elem(id)
                        .is_some_and(|e| matches!(e.tag.as_str(), "template" | "svg" | "math"))
                });
                if !blocked {
                    let ancestor_id = open[pos];
                    let is_table = doc.elem(ancestor_id).is_some_and(|e| e.tag == "table");
                    if is_table
                        || open[pos + 1..].iter().any(|&id| {
                            doc.elem(id)
                                .is_some_and(|e| matches!(e.tag.as_str(), "tr" | "td" | "th"))
                        })
                    {
                        open.truncate(pos + 1);
                    }
                    if is_table {
                        let tbody = doc.create_element("tbody", Vec::new());
                        doc.append_child(ancestor_id, tbody);
                        if open.len() < MAX_DOM_DEPTH {
                            open.push(tbody);
                        }
                    }
                }
            }
            return;
        }
        "thead" | "tbody" | "tfoot" => {
            if let Some(pos) = open
                .iter()
                .rposition(|&id| doc.elem(id).is_some_and(|e| e.tag == "table"))
            {
                let blocked = open[pos + 1..].iter().any(|&id| {
                    doc.elem(id)
                        .is_some_and(|e| matches!(e.tag.as_str(), "template" | "svg" | "math"))
                });
                if !blocked
                    && open[pos + 1..].iter().any(|&id| {
                        doc.elem(id)
                            .is_some_and(|e| matches!(e.tag.as_str(), "thead" | "tbody" | "tfoot"))
                    })
                {
                    open.truncate(pos + 1);
                }
            }
            return;
        }
        "td" | "th" => {
            if let Some(pos) = open
                .iter()
                .rposition(|&id| doc.elem(id).is_some_and(|e| e.tag == "tr"))
            {
                let blocked = open[pos + 1..].iter().any(|&id| {
                    doc.elem(id).is_some_and(|e| {
                        matches!(e.tag.as_str(), "table" | "template" | "svg" | "math")
                    })
                });
                if !blocked
                    && open[pos + 1..].iter().any(|&id| {
                        doc.elem(id)
                            .is_some_and(|e| matches!(e.tag.as_str(), "td" | "th"))
                    })
                {
                    open.truncate(pos + 1);
                }
            }
            return;
        }
        "li" => {
            if let Some(pos) = open.iter().rposition(|&id| {
                doc.elem(id)
                    .is_some_and(|e| matches!(e.tag.as_str(), "ul" | "ol"))
            }) {
                let blocked = open[pos + 1..].iter().any(|&id| {
                    doc.elem(id).is_some_and(|e| {
                        matches!(e.tag.as_str(), "table" | "template" | "svg" | "math")
                    })
                });
                if !blocked
                    && open[pos + 1..]
                        .iter()
                        .any(|&id| doc.elem(id).is_some_and(|e| e.tag == "li"))
                {
                    open.truncate(pos + 1);
                }
            }
        }
        _ => {}
    }

    if closes_p(next_tag) {
        for idx in (1..open.len()).rev() {
            let Some(tag) = doc.elem(open[idx]).map(|e| e.tag.as_str()) else {
                continue;
            };
            if tag == "p" {
                open.truncate(idx);
                break;
            }
            if is_p_scope_boundary(tag) {
                break;
            }
        }
    }

    let top_tag = open
        .last()
        .and_then(|&id| doc.elem(id))
        .map(|e| e.tag.as_str());
    let should_close = match (top_tag, next_tag) {
        (Some("dt" | "dd"), "dt" | "dd") => true,
        (Some("option"), "option" | "optgroup") => true,
        (Some("head"), "body") => true,
        _ => false,
    };
    if should_close && open.len() > 1 {
        open.pop();
    }
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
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
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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
        assert_eq!(doc.parent_of(inner_td), Some(inner_table));
        assert_eq!(doc.text_content(inner_td), "inner");

        let list_doc = parse_html("<ul><li><table><li>inside</li></table></li></ul>");
        let lis = list_doc.query_selector_all(list_doc.root, "li");
        assert_eq!(lis.len(), 2);
        let inner_tbl = list_doc.query_selector(list_doc.root, "table").unwrap();
        assert_eq!(list_doc.parent_of(inner_tbl), Some(lis[0]));
        assert_eq!(list_doc.parent_of(lis[1]), Some(inner_tbl));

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
}
