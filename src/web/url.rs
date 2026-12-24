use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
    pub raw: String,
}

impl ParsedUrl {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        let colon = s.find(':')?;
        let scheme = s[..colon].to_ascii_lowercase();
        if scheme.is_empty()
            || !scheme.bytes().next()?.is_ascii_alphabetic()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return None;
        }
        let rest = &s[colon + 1..];
        let (before_frag, fragment) = match rest.split_once('#') {
            Some((a, f)) => (a, Some(f.to_string())),
            None => (rest, None),
        };
        if scheme == "data" || scheme == "about" || scheme == "javascript" || scheme == "mailto" {
            return Some(Self {
                scheme,
                host: String::new(),
                port: None,
                path: before_frag.to_string(),
                query: None,
                fragment,
                raw: s.to_string(),
            });
        }
        let (before_query, query) = match before_frag.split_once('?') {
            Some((a, q)) => (a, Some(q.to_string())),
            None => (before_frag, None),
        };
        if let Some(after_slashes) = before_query.strip_prefix("//") {
            let (authority, path_raw) = match after_slashes.find('/') {
                Some(i) => (&after_slashes[..i], &after_slashes[i..]),
                None => (after_slashes, "/"),
            };
            let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            let (host, port) = if host_port.starts_with('[') {
                match host_port.find(']') {
                    Some(end) => {
                        let h = &host_port[..=end];
                        let p = host_port[end + 1..]
                            .strip_prefix(':')
                            .filter(|ps| !ps.is_empty())
                            .and_then(|ps| ps.parse::<u16>().ok());
                        (h.to_ascii_lowercase(), p)
                    }
                    None => (host_port.to_ascii_lowercase(), None),
                }
            } else if let Some((h, ps)) = host_port.rsplit_once(':') {
                if ps.is_empty() {
                    (h.to_ascii_lowercase(), None)
                } else if let Ok(p) = ps.parse::<u16>() {
                    (h.to_ascii_lowercase(), Some(p))
                } else {
                    (host_port.to_ascii_lowercase(), None)
                }
            } else {
                (host_port.to_ascii_lowercase(), None)
            };
            let path = normalize_path(if path_raw.is_empty() { "/" } else { path_raw });
            let rebuilt = build_raw(&scheme, &host, port, &path, query.as_deref(), fragment.as_deref());
            Some(Self {
                scheme,
                host,
                port,
                path,
                query,
                fragment,
                raw: rebuilt,
            })
        } else {
            let path = before_query.to_string();
            Some(Self {
                scheme,
                host: String::new(),
                port: None,
                path,
                query,
                fragment,
                raw: s.to_string(),
            })
        }
    }

    pub fn resolve(&self, rel: &str) -> Option<Self> {
        let r = rel.trim();
        if r.is_empty() {
            return Some(self.clone());
        }
        if let Some(frag) = r.strip_prefix('#') {
            let raw = build_raw(
                &self.scheme,
                &self.host,
                self.port,
                &self.path,
                self.query.as_deref(),
                Some(frag),
            );
            return Some(Self {
                fragment: Some(frag.to_string()),
                raw,
                ..self.clone()
            });
        }
        if has_explicit_scheme(r) {
            if let Some(parsed) = Self::parse(r) {
                return Some(parsed);
            }
        }
        if r.starts_with("//") {
            return Self::parse(&format!("{}:{r}", self.scheme));
        }
        let (before_frag, fragment) = match r.split_once('#') {
            Some((a, f)) => (a, Some(f.to_string())),
            None => (r, None),
        };
        if let Some(q) = before_frag.strip_prefix('?') {
            let raw = build_raw(
                &self.scheme,
                &self.host,
                self.port,
                &self.path,
                Some(q),
                fragment.as_deref(),
            );
            return Some(Self {
                query: Some(q.to_string()),
                fragment,
                raw,
                ..self.clone()
            });
        }
        let (path_part, query) = match before_frag.split_once('?') {
            Some((p, q)) => (p, Some(q.to_string())),
            None => (before_frag, None),
        };
        let combined = if path_part.starts_with('/') {
            normalize_path(path_part)
        } else {
            let base_dir = match self.path.rfind('/') {
                Some(i) => &self.path[..=i],
                None => "/",
            };
            normalize_path(&format!("{base_dir}{path_part}"))
        };
        let raw = build_raw(
            &self.scheme,
            &self.host,
            self.port,
            &combined,
            query.as_deref(),
            fragment.as_deref(),
        );
        Some(Self {
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            port: self.port,
            path: combined,
            query,
            fragment,
            raw,
        })
    }

    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(match self.scheme.as_str() {
            "https" => 443,
            "http" => 80,
            _ => 0,
        })
    }

    pub fn origin(&self) -> String {
        if self.host.is_empty() {
            return format!("{}:", self.scheme);
        }
        match self.port {
            Some(p)
                if !((self.scheme == "https" && p == 443)
                    || (self.scheme == "http" && p == 80)) =>
            {
                format!("{}://{}:{p}", self.scheme, self.host)
            }
            _ => format!("{}://{}", self.scheme, self.host),
        }
    }

    pub fn path_and_query(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path),
            None => self.path.clone(),
        }
    }

    #[cfg(test)]
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        self.query.as_deref().map(parse_query).unwrap_or_default()
    }

    pub fn to_file_path(&self) -> Option<std::path::PathBuf> {
        if self.scheme != "file" {
            return None;
        }
        let decoded = percent_decode(&self.path);
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        let normalized = if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
            trimmed.replace('/', "\\")
        } else if !self.host.is_empty() {
            format!("\\\\{}{}", self.host, decoded.replace('/', "\\"))
        } else {
            decoded.replace('/', "\\")
        };
        Some(std::path::PathBuf::from(normalized))
    }

    pub fn decode_data(&self) -> Option<(String, Vec<u8>)> {
        if self.scheme != "data" {
            return None;
        }
        let (meta, body) = self.path.split_once(',')?;
        let is_b64 = meta.len() >= 7 && meta.as_bytes()[meta.len() - 7..].eq_ignore_ascii_case(b";base64");
        let mime_part = if is_b64 { &meta[..meta.len() - 7] } else { meta };
        let mime = if mime_part.is_empty() {
            "text/plain;charset=US-ASCII".to_string()
        } else {
            mime_part.to_string()
        };
        let bytes = if is_b64 {
            b64_decode(body)?
        } else {
            percent_decode_bytes(body)
        };
        Some((mime, bytes))
    }
}

impl fmt::Display for ParsedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

fn build_raw(
    scheme: &str,
    host: &str,
    port: Option<u16>,
    path: &str,
    query: Option<&str>,
    fragment: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(scheme);
    out.push_str("://");
    out.push_str(host);
    if let Some(p) = port {
        let default = (scheme == "https" && p == 443) || (scheme == "http" && p == 80);
        if !default {
            out.push(':');
            out.push_str(&p.to_string());
        }
    }
    if !path.starts_with('/') && !host.is_empty() {
        out.push('/');
    }
    out.push_str(path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

fn has_explicit_scheme(s: &str) -> bool {
    let Some((prefix, rest)) = s.split_once(':') else {
        return false;
    };
    if prefix.is_empty()
        || !prefix.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
    {
        return false;
    }
    rest.starts_with("//")
        || matches!(
            prefix,
            "mailto" | "data" | "javascript" | "blob" | "about" | "tel" | "file" | "chrome-extension"
        )
}

pub fn normalize_path(path: &str) -> String {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut segs: Vec<&str> = trimmed.split('/').collect();
    if path.ends_with('/') && !segs.is_empty() {
        segs.pop();
    }
    let mut stack: Vec<&str> = Vec::new();
    for seg in segs {
        match seg {
            "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    if stack.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for s in stack {
        out.push('/');
        out.push_str(s);
    }
    if trailing_slash {
        out.push('/');
    }
    out
}

pub fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (
                percent_decode(&k.replace('+', " ")),
                percent_decode(&v.replace('+', " ")),
            ),
            None => (percent_decode(&p.replace('+', " ")), String::new()),
        })
        .collect()
}

pub fn percent_decode(s: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(s)).into_owned()
}

pub fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

pub fn encode_form_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z'
            | b'A'..=b'Z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub fn b64_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(LUT[((n >> 18) & 63) as usize] as char);
        out.push(LUT[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            LUT[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            LUT[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_resolve_urls() {
        let base = ParsedUrl::parse("https://Example.COM:443/docs/v1/page.html?a=1#top").unwrap();
        assert_eq!(base.scheme, "https");
        assert_eq!(base.host, "example.com");
        assert_eq!(base.effective_port(), 443);
        assert_eq!(base.origin(), "https://example.com");
        assert_eq!(base.path, "/docs/v1/page.html");
        assert_eq!(base.query.as_deref(), Some("a=1"));
        assert_eq!(base.fragment.as_deref(), Some("top"));
        assert_eq!(base.raw, "https://example.com/docs/v1/page.html?a=1#top");

        assert_eq!(
            base.resolve("../v2/guide.html?x=2").unwrap().raw,
            "https://example.com/docs/v2/guide.html?x=2"
        );
        assert_eq!(
            base.resolve("/root.css").unwrap().raw,
            "https://example.com/root.css"
        );
        assert_eq!(
            base.resolve("//cdn.example.net/a.png").unwrap().raw,
            "https://cdn.example.net/a.png"
        );
        assert_eq!(
            base.resolve("#sec").unwrap().raw,
            "https://example.com/docs/v1/page.html?a=1#sec"
        );
        assert_eq!(
            base.resolve("?b=hello+world%21").unwrap().query_pairs(),
            vec![("b".into(), "hello world!".into())]
        );
    }

    #[test]
    fn data_file_and_extension_schemes() {
        let d = ParsedUrl::parse("data:text/plain;base64,SGVsbG8=").unwrap();
        let (mime, bytes) = d.decode_data().unwrap();
        assert_eq!(mime, "text/plain");
        assert_eq!(bytes, b"Hello");

        let f = ParsedUrl::parse("file:///C:/Users/test/hello%20world.html").unwrap();
        assert_eq!(
            f.to_file_path().unwrap(),
            std::path::PathBuf::from(r"C:\Users\test\hello world.html")
        );

        let e = ParsedUrl::parse("chrome-extension://abcdefghijklmnop/popup.html?tab=1").unwrap();
        assert_eq!(e.scheme, "chrome-extension");
        assert_eq!(e.host, "abcdefghijklmnop");
        assert_eq!(e.path, "/popup.html");
        assert_eq!(e.resolve("app.js").unwrap().raw, "chrome-extension://abcdefghijklmnop/app.js");
    }

    #[test]
    fn base64_and_encoding_roundtrip() {
        let msg = b"Madify pure Rust engine!";
        assert_eq!(b64_decode(&b64_encode(msg)).unwrap(), msg);
        assert_eq!(encode_form_component("a b&é"), "a+b%26%C3%A9");
        assert_eq!(percent_decode(&encode_uri_component("xin chào/1?2")), "xin chào/1?2");
    }

    #[test]
    fn relative_colon_empty_port_double_slash_and_ci_base64() {
        let wiki = ParsedUrl::parse("https://en.wikipedia.org/wiki/Main_Page").unwrap();
        assert_eq!(
            wiki.resolve("Category:Rust").unwrap().raw,
            "https://en.wikipedia.org/wiki/Category:Rust"
        );
        assert_eq!(
            wiki.resolve("mailto:user@example.com").unwrap().scheme,
            "mailto"
        );

        let empty_port = ParsedUrl::parse("https://example.com:/foo").unwrap();
        assert_eq!(empty_port.port, None);
        assert_eq!(empty_port.raw, "https://example.com/foo");

        let empty_v6_port = ParsedUrl::parse("https://[::1]:/foo").unwrap();
        assert_eq!(empty_v6_port.port, None);
        assert_eq!(empty_v6_port.raw, "https://[::1]/foo");

        assert_eq!(
            normalize_path("/web/2026/https://a.com"),
            "/web/2026/https://a.com"
        );
        assert_eq!(
            normalize_path("/web/2026/./x/../https://a.com"),
            "/web/2026/https://a.com"
        );

        let d = ParsedUrl::parse("data:text/plain;BASE64,SGVsbG8=").unwrap();
        let (mime, bytes) = d.decode_data().unwrap();
        assert_eq!(mime, "text/plain");
        assert_eq!(bytes, b"Hello");
    }
}
