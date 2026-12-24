use crate::web::dom::{Document, NodeId};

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

        if is_raw_text_tag(&tag) && !self_closing {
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
        } else if !self_closing && !is_void_tag(&tag) {
            open.push(node);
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
    if let Some(pos) = open
        .iter()
        .rposition(|&id| doc.elem(id).is_some_and(|e| e.tag == tag))
    {
        open.truncate(pos);
    }
}

fn auto_close_before(doc: &Document, open: &mut Vec<NodeId>, next_tag: &str) {
    match next_tag {
        "tr" => {
            if let Some(pos) = open.iter().rposition(|&id| {
                doc.elem(id)
                    .is_some_and(|e| matches!(e.tag.as_str(), "table" | "thead" | "tbody" | "tfoot"))
            }) {
                if open[pos + 1..].iter().any(|&id| {
                    doc.elem(id)
                        .is_some_and(|e| matches!(e.tag.as_str(), "tr" | "td" | "th"))
                }) {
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
                if open[pos + 1..].iter().any(|&id| {
                    doc.elem(id)
                        .is_some_and(|e| matches!(e.tag.as_str(), "td" | "th"))
                }) {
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
                if open[pos + 1..]
                    .iter()
                    .any(|&id| doc.elem(id).is_some_and(|e| e.tag == "li"))
                {
                    open.truncate(pos + 1);
                }
            }
            return;
        }
        _ => {}
    }

    let top_tag = open
        .last()
        .and_then(|&id| doc.elem(id))
        .map(|e| e.tag.as_str());
    let should_close = match (top_tag, next_tag) {
        (Some("p"), t)
            if matches!(
                t,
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
            ) =>
        {
            true
        }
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
    let s = match ent {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "laquo" => "«",
        "raquo" => "»",
        "lsaquo" => "‹",
        "rsaquo" => "›",
        "bull" => "•",
        "middot" => "·",
        "minus" => "−",
        "times" => "×",
        "divide" => "÷",
        "plusmn" => "±",
        "le" => "≤",
        "ge" => "≥",
        "ne" => "≠",
        "infin" => "∞",
        "frac12" => "½",
        "frac14" => "¼",
        "frac34" => "¾",
        "micro" => "µ",
        "para" => "¶",
        "sect" => "§",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "deg" => "°",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "larr" => "←",
        "rarr" => "→",
        "uarr" => "↑",
        "darr" => "↓",
        "harr" => "↔",
        "eacute" => "é",
        "egrave" => "è",
        "aacute" => "á",
        "oacute" => "ó",
        "uacute" => "ú",
        "uuml" => "ü",
        "ouml" => "ö",
        "auml" => "ä",
        "ntilde" => "ñ",
        "ccedil" => "ç",
        _ => return None,
    };
    Some(s.to_string())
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
}
