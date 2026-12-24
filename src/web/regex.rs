use std::collections::HashMap;

const MAX_REGEX_STEPS: usize = 200_000;
const MAX_GROUPS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegexFlags {
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub sticky: bool,
    pub unicode: bool,
}

impl RegexFlags {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut f = Self::default();
        for ch in raw.chars() {
            match ch {
                'g' => {
                    if f.global {
                        return Err("duplicate flag 'g'".into());
                    }
                    f.global = true;
                }
                'i' => {
                    if f.ignore_case {
                        return Err("duplicate flag 'i'".into());
                    }
                    f.ignore_case = true;
                }
                'm' => {
                    if f.multiline {
                        return Err("duplicate flag 'm'".into());
                    }
                    f.multiline = true;
                }
                's' => {
                    if f.dot_all {
                        return Err("duplicate flag 's'".into());
                    }
                    f.dot_all = true;
                }
                'y' => {
                    if f.sticky {
                        return Err("duplicate flag 'y'".into());
                    }
                    f.sticky = true;
                }
                'u' => {
                    if f.unicode {
                        return Err("duplicate flag 'u'".into());
                    }
                    f.unicode = true;
                }
                'd' | 'v' => {}
                other => return Err(format!("invalid regex flag '{other}'")),
            }
        }
        Ok(f)
    }

    pub fn as_string(&self) -> String {
        let mut s = String::new();
        if self.global {
            s.push('g');
        }
        if self.ignore_case {
            s.push('i');
        }
        if self.multiline {
            s.push('m');
        }
        if self.dot_all {
            s.push('s');
        }
        if self.unicode {
            s.push('u');
        }
        if self.sticky {
            s.push('y');
        }
        s
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegexMatch {
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<String>>,
    pub named: HashMap<String, Option<String>>,
}

#[derive(Clone, Debug)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

#[derive(Clone, Debug)]
enum Node {
    Lit(char),
    Any,
    AnchorStart,
    AnchorEnd,
    WordBound,
    NonWordBound,
    Class { negated: bool, items: Vec<ClassItem> },
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Group { index: usize, inner: Box<Node> },
    NonCap(Box<Node>),
    Lookahead { positive: bool, inner: Box<Node> },
    BackRef(usize),
    Repeat {
        inner: Box<Node>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
}

#[derive(Clone, Debug)]
pub struct JsRegex {
    pub pattern: String,
    pub flags: RegexFlags,
    root: Node,
    group_count: usize,
    named_groups: Vec<(String, usize)>,
}

impl JsRegex {
    pub fn compile(pattern: &str, flags: RegexFlags) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser {
            chars: &chars,
            pos: 0,
            group_count: 0,
            named_groups: Vec::new(),
        };
        let root = p.parse_alt()?;
        if p.pos != chars.len() {
            return Err("unexpected ')' in regex".into());
        }
        Ok(Self {
            pattern: pattern.to_string(),
            flags,
            root,
            group_count: p.group_count,
            named_groups: p.named_groups,
        })
    }

    pub fn is_match(&self, input: &str) -> bool {
        self.exec_at(input, 0).ok().flatten().is_some()
    }

    pub fn exec_at(&self, input: &str, start_char: usize) -> Result<Option<RegexMatch>, String> {
        let chars: Vec<char> = input.chars().collect();
        if start_char > chars.len() {
            return Ok(None);
        }
        let mut steps = 0usize;
        let max_start = if self.flags.sticky {
            start_char
        } else {
            chars.len()
        };
        for start in start_char..=max_start {
            let mut caps: Vec<Option<(usize, usize)>> = vec![None; self.group_count + 1];
            caps[0] = Some((start, start));
            let mut matched_end = None;
            let hit = self.run_node(
                &self.root,
                &chars,
                start,
                &mut caps,
                &[],
                &mut steps,
                &mut matched_end,
            )?;
            if hit {
                if let Some(end) = matched_end {
                    let mut groups = Vec::with_capacity(self.group_count + 1);
                    groups.push(Some(slice_chars(&chars, start, end)));
                    for cap in caps.iter().skip(1) {
                        groups.push(cap.map(|(s, e)| slice_chars(&chars, s, e)));
                    }
                    let mut named = HashMap::new();
                    for (name, idx) in &self.named_groups {
                        let val = groups.get(*idx).cloned().flatten();
                        named.insert(name.clone(), val);
                    }
                    return Ok(Some(RegexMatch {
                        start,
                        end,
                        groups,
                        named,
                    }));
                }
            }
        }
        Ok(None)
    }

    pub fn find_all(&self, input: &str) -> Result<Vec<RegexMatch>, String> {
        let len = input.chars().count();
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos <= len {
            match self.exec_at(input, pos)? {
                Some(m) => {
                    let next = if m.end == m.start { m.end + 1 } else { m.end };
                    out.push(m);
                    pos = next;
                }
                None => break,
            }
        }
        Ok(out)
    }

    pub fn replace_with<F>(&self, input: &str, all: bool, mut replacer: F) -> Result<String, String>
    where
        F: FnMut(&RegexMatch) -> String,
    {
        let chars: Vec<char> = input.chars().collect();
        let mut out = String::new();
        let mut cursor = 0usize;
        let mut search_pos = 0usize;
        while search_pos <= chars.len() {
            match self.exec_at(input, search_pos)? {
                Some(m) => {
                    for &c in &chars[cursor..m.start] {
                        out.push(c);
                    }
                    out.push_str(&replacer(&m));
                    cursor = m.end;
                    if !all {
                        break;
                    }
                    search_pos = if m.end == m.start { m.end + 1 } else { m.end };
                }
                None => break,
            }
        }
        for &c in &chars[cursor..] {
            out.push(c);
        }
        Ok(out)
    }

    pub fn split(&self, input: &str, limit: Option<usize>) -> Result<Vec<Option<String>>, String> {
        let max_len = limit.unwrap_or(usize::MAX);
        if max_len == 0 {
            return Ok(Vec::new());
        }
        let chars: Vec<char> = input.chars().collect();
        let mut out: Vec<Option<String>> = Vec::new();
        let mut last_end = 0usize;
        let mut pos = 0usize;
        while pos <= chars.len() {
            if out.len() >= max_len {
                return Ok(out);
            }
            match self.exec_at(input, pos)? {
                Some(m) => {
                    if m.start == last_end && m.end == last_end && m.end < chars.len() {
                        pos += 1;
                        continue;
                    }
                    if m.start == chars.len() && m.end == chars.len() && !chars.is_empty() {
                        break;
                    }
                    out.push(Some(slice_chars(&chars, last_end, m.start)));
                    if out.len() >= max_len {
                        return Ok(out);
                    }
                    for g in m.groups.into_iter().skip(1) {
                        out.push(g);
                        if out.len() >= max_len {
                            return Ok(out);
                        }
                    }
                    last_end = m.end;
                    pos = if m.end == m.start { m.end + 1 } else { m.end };
                }
                None => break,
            }
        }
        if out.len() < max_len {
            out.push(Some(slice_chars(&chars, last_end, chars.len())));
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_cont<'a>(
        &'a self,
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        cont: &[Cont<'a>],
        steps: &mut usize,
        matched_end: &mut Option<usize>,
    ) -> Result<bool, String> {
        let Some((head, tail)) = cont.split_first() else {
            *matched_end = Some(pos);
            return Ok(true);
        };
        match head {
            Cont::Seq(nodes, idx) => {
                if *idx >= nodes.len() {
                    self.run_cont(chars, pos, caps, tail, steps, matched_end)
                } else {
                    let mut next = Vec::with_capacity(tail.len() + 1);
                    if *idx + 1 < nodes.len() {
                        next.push(Cont::Seq(nodes, *idx + 1));
                    }
                    next.extend_from_slice(tail);
                    self.run_node(&nodes[*idx], chars, pos, caps, &next, steps, matched_end)
                }
            }
            Cont::EndGroup(index) => {
                let prev = caps[*index];
                if let Some((s, _)) = prev {
                    caps[*index] = Some((s, pos));
                }
                let ok = self.run_cont(chars, pos, caps, tail, steps, matched_end)?;
                if !ok {
                    caps[*index] = prev;
                }
                Ok(ok)
            }
            Cont::Repeat {
                inner,
                min,
                max,
                greedy,
                count,
                start_pos,
            } => self.run_repeat(
                inner,
                *min,
                *max,
                *greedy,
                *count,
                *start_pos,
                chars,
                pos,
                caps,
                tail,
                steps,
                matched_end,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_node<'a>(
        &'a self,
        node: &'a Node,
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        cont: &[Cont<'a>],
        steps: &mut usize,
        matched_end: &mut Option<usize>,
    ) -> Result<bool, String> {
        *steps += 1;
        if *steps > MAX_REGEX_STEPS {
            return Err("regex step limit exceeded".into());
        }
        match node {
            Node::Lit(target) => {
                if pos < chars.len() && char_eq(chars[pos], *target, self.flags.ignore_case) {
                    self.run_cont(chars, pos + 1, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::Any => {
                if pos < chars.len() && (self.flags.dot_all || !is_line_terminator(chars[pos])) {
                    self.run_cont(chars, pos + 1, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::AnchorStart => {
                let ok = pos == 0 || (self.flags.multiline && is_line_terminator(chars[pos - 1]));
                if ok {
                    self.run_cont(chars, pos, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::AnchorEnd => {
                let ok = pos == chars.len()
                    || (self.flags.multiline && is_line_terminator(chars[pos]));
                if ok {
                    self.run_cont(chars, pos, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::WordBound => {
                if is_word_boundary(chars, pos) {
                    self.run_cont(chars, pos, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::NonWordBound => {
                if !is_word_boundary(chars, pos) {
                    self.run_cont(chars, pos, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::Class { negated, items } => {
                if pos < chars.len()
                    && match_class(chars[pos], items, *negated, self.flags.ignore_case)
                {
                    self.run_cont(chars, pos + 1, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::Seq(nodes) => {
                if nodes.is_empty() {
                    self.run_cont(chars, pos, caps, cont, steps, matched_end)
                } else if nodes.len() == 1 {
                    self.run_node(&nodes[0], chars, pos, caps, cont, steps, matched_end)
                } else {
                    let mut next = Vec::with_capacity(cont.len() + 1);
                    next.push(Cont::Seq(nodes, 1));
                    next.extend_from_slice(cont);
                    self.run_node(&nodes[0], chars, pos, caps, &next, steps, matched_end)
                }
            }
            Node::Alt(branches) => {
                let saved = caps.clone();
                for br in branches {
                    if self.run_node(br, chars, pos, caps, cont, steps, matched_end)? {
                        return Ok(true);
                    }
                    *caps = saved.clone();
                }
                Ok(false)
            }
            Node::Group { index, inner } => {
                let prev = caps[*index];
                caps[*index] = Some((pos, pos));
                let mut next = Vec::with_capacity(cont.len() + 1);
                next.push(Cont::EndGroup(*index));
                next.extend_from_slice(cont);
                let ok = self.run_node(inner, chars, pos, caps, &next, steps, matched_end)?;
                if !ok {
                    caps[*index] = prev;
                }
                Ok(ok)
            }
            Node::NonCap(inner) => {
                self.run_node(inner, chars, pos, caps, cont, steps, matched_end)
            }
            Node::Lookahead { positive, inner } => {
                let saved = caps.clone();
                let mut dummy_end = None;
                let hit = self.run_node(inner, chars, pos, caps, &[], steps, &mut dummy_end)?;
                if !*positive || !hit {
                    *caps = saved;
                }
                if hit == *positive {
                    self.run_cont(chars, pos, caps, cont, steps, matched_end)
                } else {
                    Ok(false)
                }
            }
            Node::BackRef(idx) => {
                let Some(Some((s, e))) = caps.get(*idx).copied() else {
                    return self.run_cont(chars, pos, caps, cont, steps, matched_end);
                };
                let len = e - s;
                if pos + len > chars.len() {
                    return Ok(false);
                }
                for i in 0..len {
                    if !char_eq(chars[pos + i], chars[s + i], self.flags.ignore_case) {
                        return Ok(false);
                    }
                }
                self.run_cont(chars, pos + len, caps, cont, steps, matched_end)
            }
            Node::Repeat {
                inner,
                min,
                max,
                greedy,
            } => self.run_repeat(
                inner,
                *min,
                *max,
                *greedy,
                0,
                usize::MAX,
                chars,
                pos,
                caps,
                cont,
                steps,
                matched_end,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_repeat<'a>(
        &'a self,
        inner: &'a Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        count: usize,
        prev_start: usize,
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        cont: &[Cont<'a>],
        steps: &mut usize,
        matched_end: &mut Option<usize>,
    ) -> Result<bool, String> {
        *steps += 1;
        if *steps > MAX_REGEX_STEPS {
            return Err("regex step limit exceeded".into());
        }
        if count > min && pos == prev_start {
            return self.run_cont(chars, pos, caps, cont, steps, matched_end);
        }
        let can_more = max.is_none_or(|m| count < m);
        if count < min {
            let mut next = Vec::with_capacity(cont.len() + 1);
            next.push(Cont::Repeat {
                inner,
                min,
                max,
                greedy,
                count: count + 1,
                start_pos: pos,
            });
            next.extend_from_slice(cont);
            return self.run_node(inner, chars, pos, caps, &next, steps, matched_end);
        }
        if !can_more {
            return self.run_cont(chars, pos, caps, cont, steps, matched_end);
        }
        let saved = caps.clone();
        if greedy {
            let mut next = Vec::with_capacity(cont.len() + 1);
            next.push(Cont::Repeat {
                inner,
                min,
                max,
                greedy,
                count: count + 1,
                start_pos: pos,
            });
            next.extend_from_slice(cont);
            if self.run_node(inner, chars, pos, caps, &next, steps, matched_end)? {
                return Ok(true);
            }
            *caps = saved;
            self.run_cont(chars, pos, caps, cont, steps, matched_end)
        } else {
            if self.run_cont(chars, pos, caps, cont, steps, matched_end)? {
                return Ok(true);
            }
            *caps = saved;
            let mut next = Vec::with_capacity(cont.len() + 1);
            next.push(Cont::Repeat {
                inner,
                min,
                max,
                greedy,
                count: count + 1,
                start_pos: pos,
            });
            next.extend_from_slice(cont);
            self.run_node(inner, chars, pos, caps, &next, steps, matched_end)
        }
    }
}

#[derive(Clone, Copy)]
enum Cont<'a> {
    Seq(&'a [Node], usize),
    EndGroup(usize),
    Repeat {
        inner: &'a Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        count: usize,
        start_pos: usize,
    },
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    group_count: usize,
    named_groups: Vec<(String, usize)>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            let quant = self.parse_quantifier(&atom)?;
            items.push(quant);
        }
        if items.len() == 1 {
            Ok(items.pop().unwrap())
        } else {
            Ok(Node::Seq(items))
        }
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let ch = self.next().ok_or_else(|| "unexpected end of regex".to_string())?;
        match ch {
            '.' => Ok(Node::Any),
            '^' => Ok(Node::AnchorStart),
            '$' => Ok(Node::AnchorEnd),
            '[' => self.parse_class(),
            '(' => self.parse_group(),
            '\\' => self.parse_escape_atom(),
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{ch}'")),
            other => Ok(Node::Lit(other)),
        }
    }

    fn parse_group(&mut self) -> Result<Node, String> {
        if self.peek() == Some('?') {
            self.pos += 1;
            match self.peek() {
                Some(':') => {
                    self.pos += 1;
                    let inner = self.parse_alt()?;
                    self.expect(')')?;
                    Ok(Node::NonCap(Box::new(inner)))
                }
                Some('=') => {
                    self.pos += 1;
                    let inner = self.parse_alt()?;
                    self.expect(')')?;
                    Ok(Node::Lookahead {
                        positive: true,
                        inner: Box::new(inner),
                    })
                }
                Some('!') => {
                    self.pos += 1;
                    let inner = self.parse_alt()?;
                    self.expect(')')?;
                    Ok(Node::Lookahead {
                        positive: false,
                        inner: Box::new(inner),
                    })
                }
                Some('<') => {
                    self.pos += 1;
                    let mut name = String::new();
                    while let Some(c) = self.next() {
                        if c == '>' {
                            break;
                        }
                        name.push(c);
                    }
                    if name.is_empty() {
                        return Err("empty named capture group".into());
                    }
                    if self.group_count >= MAX_GROUPS {
                        return Err("too many capture groups".into());
                    }
                    self.group_count += 1;
                    let idx = self.group_count;
                    self.named_groups.push((name, idx));
                    let inner = self.parse_alt()?;
                    self.expect(')')?;
                    Ok(Node::Group {
                        index: idx,
                        inner: Box::new(inner),
                    })
                }
                _ => Err("unsupported regex group syntax".into()),
            }
        } else {
            if self.group_count >= MAX_GROUPS {
                return Err("too many capture groups".into());
            }
            self.group_count += 1;
            let idx = self.group_count;
            let inner = self.parse_alt()?;
            self.expect(')')?;
            Ok(Node::Group {
                index: idx,
                inner: Box::new(inner),
            })
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Node, String> {
        let ch = self.next().ok_or_else(|| "trailing backslash in regex".to_string())?;
        match ch {
            'b' => Ok(Node::WordBound),
            'B' => Ok(Node::NonWordBound),
            'd' => Ok(Node::Class { negated: false, items: vec![ClassItem::Digit] }),
            'D' => Ok(Node::Class { negated: false, items: vec![ClassItem::NonDigit] }),
            'w' => Ok(Node::Class { negated: false, items: vec![ClassItem::Word] }),
            'W' => Ok(Node::Class { negated: false, items: vec![ClassItem::NonWord] }),
            's' => Ok(Node::Class { negated: false, items: vec![ClassItem::Space] }),
            'S' => Ok(Node::Class { negated: false, items: vec![ClassItem::NonSpace] }),
            '1'..='9' => {
                let mut num = (ch as u8 - b'0') as usize;
                if let Some(d @ '0'..='9') = self.peek() {
                    let cand = num * 10 + (d as u8 - b'0') as usize;
                    if cand <= self.group_count {
                        num = cand;
                        self.pos += 1;
                    }
                }
                Ok(Node::BackRef(num))
            }
            other => Ok(Node::Lit(self.decode_char_escape(other)?)),
        }
    }

    fn decode_char_escape(&mut self, ch: char) -> Result<char, String> {
        match ch {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'f' => Ok('\u{000C}'),
            'v' => Ok('\u{000B}'),
            '0' => Ok('\0'),
            'x' => self.parse_hex(2),
            'u' => {
                if self.peek() == Some('{') {
                    self.pos += 1;
                    let mut val = 0u32;
                    let mut any = false;
                    while let Some(c) = self.next() {
                        if c == '}' {
                            break;
                        }
                        val = val * 16 + c.to_digit(16).ok_or("invalid \\u{} escape")?;
                        any = true;
                    }
                    if !any {
                        return Err("empty \\u{} escape".into());
                    }
                    char::from_u32(val).ok_or_else(|| "invalid code point".into())
                } else {
                    self.parse_hex(4)
                }
            }
            other => Ok(other),
        }
    }

    fn parse_hex(&mut self, digits: usize) -> Result<char, String> {
        let mut val = 0u32;
        for _ in 0..digits {
            let c = self.next().ok_or("incomplete hex escape")?;
            val = val * 16 + c.to_digit(16).ok_or("invalid hex escape")?;
        }
        char::from_u32(val).ok_or_else(|| "invalid code point".into())
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        while let Some(ch) = self.next() {
            if ch == ']' {
                return Ok(Node::Class { negated, items });
            }
            if ch == '\\' {
                let esc = self.next().ok_or("unterminated escape in char class")?;
                match esc {
                    'd' => items.push(ClassItem::Digit),
                    'D' => items.push(ClassItem::NonDigit),
                    'w' => items.push(ClassItem::Word),
                    'W' => items.push(ClassItem::NonWord),
                    's' => items.push(ClassItem::Space),
                    'S' => items.push(ClassItem::NonSpace),
                    other => {
                        let c = self.decode_char_escape(other)?;
                        self.push_class_char_or_range(c, &mut items)?;
                    }
                }
            } else {
                self.push_class_char_or_range(ch, &mut items)?;
            }
        }
        Err("unterminated character class".into())
    }

    fn push_class_char_or_range(&mut self, start: char, items: &mut Vec<ClassItem>) -> Result<(), String> {
        if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&c| c != ']') {
            self.pos += 1;
            let raw = self.next().ok_or("unterminated range")?;
            let end = if raw == '\\' {
                let e = self.next().ok_or("unterminated escape in range")?;
                self.decode_char_escape(e)?
            } else {
                raw
            };
            if start > end {
                return Err("range out of order in character class".into());
            }
            items.push(ClassItem::Range(start, end));
        } else {
            items.push(ClassItem::Single(start));
        }
        Ok(())
    }

    fn parse_quantifier(&mut self, atom: &Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => {
                if let Some((lo, hi)) = self.try_parse_brace_quant() {
                    (lo, hi)
                } else {
                    return Ok(atom.clone());
                }
            }
            _ => return Ok(atom.clone()),
        };
        let greedy = if self.peek() == Some('?') {
            self.pos += 1;
            false
        } else {
            true
        };
        if matches!(
            atom,
            Node::AnchorStart | Node::AnchorEnd | Node::WordBound | Node::NonWordBound
        ) {
            return Ok(atom.clone());
        }
        Ok(Node::Repeat {
            inner: Box::new(atom.clone()),
            min,
            max,
            greedy,
        })
    }

    fn try_parse_brace_quant(&mut self) -> Option<(usize, Option<usize>)> {
        let save = self.pos;
        self.pos += 1;
        let lo = self.read_uint()?;
        let hi = match self.peek()? {
            '}' => {
                self.pos += 1;
                Some(lo)
            }
            ',' => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    None
                } else {
                    let h = self.read_uint()?;
                    if self.peek() != Some('}') || h < lo {
                        self.pos = save;
                        return None;
                    }
                    self.pos += 1;
                    Some(h)
                }
            }
            _ => {
                self.pos = save;
                return None;
            }
        };
        Some((lo, hi))
    }

    fn read_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut val = 0usize;
        while let Some(c @ '0'..='9') = self.peek() {
            val = val.saturating_mul(10).saturating_add((c as u8 - b'0') as usize);
            self.pos += 1;
        }
        if self.pos == start { None } else { Some(val) }
    }

    fn expect(&mut self, ch: char) -> Result<(), String> {
        if self.next() == Some(ch) {
            Ok(())
        } else {
            Err(format!("expected '{ch}' in regex"))
        }
    }
}

fn slice_chars(chars: &[char], start: usize, end: usize) -> String {
    chars[start..end].iter().collect()
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_word_boundary(chars: &[char], pos: usize) -> bool {
    let left = pos > 0 && is_word_char(chars[pos - 1]);
    let right = pos < chars.len() && is_word_char(chars[pos]);
    left != right
}

fn char_eq(a: char, b: char, icase: bool) -> bool {
    if a == b {
        return true;
    }
    if !icase {
        return false;
    }
    a.to_ascii_lowercase() == b.to_ascii_lowercase()
        || a.to_lowercase().eq(b.to_lowercase())
}

fn match_class(ch: char, items: &[ClassItem], negated: bool, icase: bool) -> bool {
    let mut hit = false;
    for item in items {
        let ok = match *item {
            ClassItem::Single(t) => char_eq(ch, t, icase),
            ClassItem::Range(lo, hi) => {
                if !icase {
                    ch >= lo && ch <= hi
                } else {
                    let c = ch.to_ascii_lowercase();
                    let l = lo.to_ascii_lowercase();
                    let h = hi.to_ascii_lowercase();
                    (ch >= lo && ch <= hi) || (c >= l && c <= h)
                }
            }
            ClassItem::Digit => ch.is_ascii_digit(),
            ClassItem::NonDigit => !ch.is_ascii_digit(),
            ClassItem::Word => is_word_char(ch),
            ClassItem::NonWord => !is_word_char(ch),
            ClassItem::Space => ch.is_whitespace(),
            ClassItem::NonSpace => !ch.is_whitespace(),
        };
        if ok {
            hit = true;
            break;
        }
    }
    if negated { !hit } else { hit }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_captures_and_named_groups() {
        let re = JsRegex::compile(r"^(?<user>[a-z]+)@(?<host>[a-z.]+)$", RegexFlags::parse("i").unwrap()).unwrap();
        let m = re.exec_at("Alice@Example.COM", 0).unwrap().unwrap();
        assert_eq!(m.groups[0].as_deref(), Some("Alice@Example.COM"));
        assert_eq!(m.groups[1].as_deref(), Some("Alice"));
        assert_eq!(m.named.get("host").and_then(|x| x.as_deref()), Some("Example.COM"));
        assert!(re.is_match("bob@test.org"));
        assert!(!re.is_match("invalid"));
    }

    #[test]
    fn multiline_dotall_sticky_and_lazy() {
        let m_re = JsRegex::compile(r"^bar", RegexFlags::parse("m").unwrap()).unwrap();
        assert_eq!(m_re.exec_at("foo\nbar", 0).unwrap().unwrap().start, 4);

        let s_re = JsRegex::compile(r"a.b", RegexFlags::parse("s").unwrap()).unwrap();
        assert!(s_re.is_match("a\nb"));
        let ns_re = JsRegex::compile(r"a.b", RegexFlags::default()).unwrap();
        assert!(!ns_re.is_match("a\nb"));

        let y_re = JsRegex::compile(r"\d+", RegexFlags::parse("y").unwrap()).unwrap();
        assert!(y_re.exec_at("abc123", 0).unwrap().is_none());
        assert_eq!(y_re.exec_at("abc123", 3).unwrap().unwrap().groups[0].as_deref(), Some("123"));

        let lazy = JsRegex::compile(r"<.*?>", RegexFlags::default()).unwrap();
        let first = lazy.exec_at("<b>hi</b>", 0).unwrap().unwrap();
        assert_eq!(first.groups[0].as_deref(), Some("<b>"));
    }

    #[test]
    fn backref_lookahead_replace_and_split() {
        let br = JsRegex::compile(r"\b(\w+)\s+\1\b", RegexFlags::parse("i").unwrap()).unwrap();
        assert!(br.is_match("the The quick"));
        assert!(!br.is_match("the quick"));

        let la = JsRegex::compile(r"\d+(?=px)", RegexFlags::default()).unwrap();
        assert_eq!(la.exec_at("12em 24px", 0).unwrap().unwrap().groups[0].as_deref(), Some("24"));
        let nla = JsRegex::compile(r"\bfoo(?!bar)\b", RegexFlags::default()).unwrap();
        assert!(!nla.is_match("foobar"));
        assert!(nla.is_match("foo"));

        let r = JsRegex::compile(r"(\d+)", RegexFlags::parse("g").unwrap()).unwrap();
        let out = r.replace_with("a1 b22", true, |m| format!("[{}]", m.groups[1].as_deref().unwrap())).unwrap();
        assert_eq!(out, "a[1] b[22]");

        let sp = JsRegex::compile(r"([,;])", RegexFlags::default()).unwrap();
        let parts = sp.split("a,b;c", None).unwrap();
        assert_eq!(
            parts,
            vec![
                Some("a".into()),
                Some(",".into()),
                Some("b".into()),
                Some(";".into()),
                Some("c".into()),
            ]
        );
    }

    #[test]
    fn catastrophic_backtracking_hits_step_limit() {
        let re = JsRegex::compile(r"(a+)+b", RegexFlags::default()).unwrap();
        let err = re.exec_at("aaaaaaaaaaaaaaaaaaaaaaaaaac", 0);
        assert!(err.is_err());
    }
}
