use std::collections::HashMap;

const MAX_REGEX_STEPS: usize = 200_000;
const MAX_GROUPS: usize = 256;
const MAX_REGEX_DEPTH: usize = 128;
const MAX_REGEX_REC_DEPTH: usize = 256;

struct ExecBudget {
    steps: usize,
    rec_depth: usize,
}

impl ExecBudget {
    fn new() -> Self {
        Self {
            steps: 0,
            rec_depth: 0,
        }
    }

    fn tick(&mut self) -> Result<(), String> {
        self.steps += 1;
        if self.steps > MAX_REGEX_STEPS {
            return Err("regex step limit exceeded".into());
        }
        Ok(())
    }

    fn enter(&mut self) -> Result<(), String> {
        if self.rec_depth >= MAX_REGEX_REC_DEPTH {
            return Err("regex recursion limit exceeded".into());
        }
        self.rec_depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.rec_depth = self.rec_depth.saturating_sub(1);
    }
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnicodeProp {
    Letter,
    UppercaseLetter,
    LowercaseLetter,
    TitlecaseLetter,
    ModifierLetter,
    OtherLetter,
    Number,
    DecimalNumber,
    Punctuation,
    Symbol,
    Separator,
    Other,
    Mark,
    Ascii,
    AsciiHexDigit,
    Alphabetic,
    Emoji,
    RegionalIndicator,
    EmojiModifier,
    EmojiComponent,
    EmojiPresentation,
    EmojiModifierBase,
    IdStart,
    IdContinue,
    WhiteSpace,
    ExtendedPictographic,
    HexDigit,
    CurrencySymbol,
    ConnectorPunctuation,
    DashPunctuation,
    OtherPunctuation,
    Control,
    Format,
    NonspacingMark,
    ScriptLatin,
    ScriptHan,
    ScriptHiragana,
    ScriptKatakana,
    ScriptCyrillic,
    ScriptGreek,
    ScriptArabic,
    ScriptHebrew,
    ScriptHangul,
    ScriptDevanagari,
    ScriptThai,
    ScriptCommon,
}

impl UnicodeProp {
    fn parse(raw: &str) -> Result<Self, String> {
        let lower = raw.to_ascii_lowercase();
        if let Some((key, val)) = lower.split_once('=') {
            return match key {
                "script" | "sc" | "script_extensions" | "scx" => match val {
                    "latin" => Ok(Self::ScriptLatin),
                    "han" => Ok(Self::ScriptHan),
                    "hiragana" => Ok(Self::ScriptHiragana),
                    "katakana" => Ok(Self::ScriptKatakana),
                    "cyrillic" => Ok(Self::ScriptCyrillic),
                    "greek" => Ok(Self::ScriptGreek),
                    "arabic" => Ok(Self::ScriptArabic),
                    "hebrew" => Ok(Self::ScriptHebrew),
                    "hangul" => Ok(Self::ScriptHangul),
                    "devanagari" => Ok(Self::ScriptDevanagari),
                    "thai" => Ok(Self::ScriptThai),
                    "common" => Ok(Self::ScriptCommon),
                    _ => Err(format!("unknown unicode script '{raw}'")),
                },
                "general_category" | "gc" => Self::parse_category(val, raw),
                _ => Err(format!("unknown unicode property '{raw}'")),
            };
        }
        match lower.as_str() {
            "ascii" => Ok(Self::Ascii),
            "ascii_hex_digit" | "ahex" => Ok(Self::AsciiHexDigit),
            "alpha" | "alphabetic" => Ok(Self::Alphabetic),
            "emoji" => Ok(Self::Emoji),
            "ri" | "regional_indicator" => Ok(Self::RegionalIndicator),
            "emod" | "emoji_modifier" => Ok(Self::EmojiModifier),
            "ecomp" | "emoji_component" => Ok(Self::EmojiComponent),
            "epres" | "emoji_presentation" => Ok(Self::EmojiPresentation),
            "ebase" | "emoji_modifier_base" => Ok(Self::EmojiModifierBase),
            "id_start" | "ids" => Ok(Self::IdStart),
            "id_continue" | "idc" => Ok(Self::IdContinue),
            "white_space" | "space" | "wspace" => Ok(Self::WhiteSpace),
            "extended_pictographic" | "extpict" => Ok(Self::ExtendedPictographic),
            "hex_digit" | "hex" => Ok(Self::HexDigit),
            _ => Self::parse_category(&lower, raw),
        }
    }

    fn parse_category(name: &str, raw: &str) -> Result<Self, String> {
        match name {
            "l" | "letter" => Ok(Self::Letter),
            "lu" | "uppercase_letter" => Ok(Self::UppercaseLetter),
            "ll" | "lowercase_letter" => Ok(Self::LowercaseLetter),
            "lt" | "titlecase_letter" => Ok(Self::TitlecaseLetter),
            "lm" | "modifier_letter" => Ok(Self::ModifierLetter),
            "lo" | "other_letter" => Ok(Self::OtherLetter),
            "n" | "number" => Ok(Self::Number),
            "nd" | "decimal_number" | "digit" => Ok(Self::DecimalNumber),
            "p" | "punctuation" | "punct" => Ok(Self::Punctuation),
            "pc" | "connector_punctuation" => Ok(Self::ConnectorPunctuation),
            "pd" | "dash_punctuation" => Ok(Self::DashPunctuation),
            "po" | "other_punctuation" => Ok(Self::OtherPunctuation),
            "s" | "symbol" => Ok(Self::Symbol),
            "sc" | "currency_symbol" => Ok(Self::CurrencySymbol),
            "z" | "separator" => Ok(Self::Separator),
            "c" | "other" => Ok(Self::Other),
            "cc" | "control" | "cntrl" => Ok(Self::Control),
            "cf" | "format" => Ok(Self::Format),
            "m" | "mark" | "combining_mark" => Ok(Self::Mark),
            "mn" | "nonspacing_mark" => Ok(Self::NonspacingMark),
            _ => Err(format!("unknown unicode property '{raw}'")),
        }
    }

    fn matches(self, ch: char) -> bool {
        match self {
            Self::Letter | Self::Alphabetic => ch.is_alphabetic(),
            Self::UppercaseLetter => ch.is_uppercase(),
            Self::LowercaseLetter => ch.is_lowercase(),
            Self::TitlecaseLetter => in_ranges(ch, CAT_LT),
            Self::ModifierLetter => in_ranges(ch, CAT_LM),
            Self::OtherLetter => {
                ch.is_alphabetic()
                    && !ch.is_uppercase()
                    && !ch.is_lowercase()
                    && !in_ranges(ch, CAT_LT)
                    && !in_ranges(ch, CAT_LM)
            }
            Self::Number => ch.is_numeric(),
            Self::DecimalNumber => in_ranges(ch, CAT_ND),
            Self::Punctuation => in_ranges(ch, CAT_P),
            Self::Symbol => in_ranges(ch, CAT_S),
            Self::Separator => in_ranges(ch, CAT_Z),
            Self::Mark => in_ranges(ch, CAT_M),
            Self::Other => {
                ch.is_control()
                    || in_ranges(ch, CAT_CF)
                    || is_private_use(ch)
                    || !(ch.is_alphabetic()
                        || ch.is_numeric()
                        || in_ranges(ch, CAT_P)
                        || in_ranges(ch, CAT_S)
                        || in_ranges(ch, CAT_Z)
                        || in_ranges(ch, CAT_M))
            }
            Self::Ascii => ch.is_ascii(),
            Self::AsciiHexDigit => ch.is_ascii_hexdigit(),
            Self::Emoji => in_ranges(ch, EMOJI_RANGES),
            Self::RegionalIndicator => matches!(ch, '\u{1F1E6}'..='\u{1F1FF}'),
            Self::EmojiModifier => matches!(ch, '\u{1F3FB}'..='\u{1F3FF}'),
            Self::EmojiComponent => in_ranges(ch, EMOJI_COMPONENT),
            Self::EmojiPresentation => in_ranges(ch, EMOJI_PRESENTATION),
            Self::EmojiModifierBase => in_ranges(ch, EMOJI_MODIFIER_BASE),
            Self::IdStart => is_id_start(ch),
            Self::IdContinue => is_id_continue(ch),
            Self::WhiteSpace => ch.is_whitespace(),
            Self::ExtendedPictographic => in_ranges(ch, EXT_PICTOGRAPHIC),
            Self::HexDigit => {
                ch.is_ascii_hexdigit()
                    || matches!(ch as u32, 0xFF10..=0xFF19 | 0xFF21..=0xFF26 | 0xFF41..=0xFF46)
            }
            Self::CurrencySymbol => in_ranges(ch, CAT_SC),
            Self::ConnectorPunctuation => in_ranges(ch, CAT_PC),
            Self::DashPunctuation => in_ranges(ch, CAT_PD),
            Self::OtherPunctuation => in_ranges(ch, CAT_PO),
            Self::Control => ch.is_control(),
            Self::Format => in_ranges(ch, CAT_CF),
            Self::NonspacingMark => in_ranges(ch, CAT_M) && !in_ranges(ch, CAT_MC_ME),
            Self::ScriptLatin => in_ranges(ch, SCRIPT_LATIN),
            Self::ScriptHan => in_ranges(ch, SCRIPT_HAN),
            Self::ScriptHiragana => in_ranges(ch, SCRIPT_HIRAGANA),
            Self::ScriptKatakana => in_ranges(ch, SCRIPT_KATAKANA),
            Self::ScriptCyrillic => in_ranges(ch, SCRIPT_CYRILLIC),
            Self::ScriptGreek => in_ranges(ch, SCRIPT_GREEK),
            Self::ScriptArabic => in_ranges(ch, SCRIPT_ARABIC),
            Self::ScriptHebrew => in_ranges(ch, SCRIPT_HEBREW),
            Self::ScriptHangul => in_ranges(ch, SCRIPT_HANGUL),
            Self::ScriptDevanagari => in_ranges(ch, SCRIPT_DEVANAGARI),
            Self::ScriptThai => in_ranges(ch, SCRIPT_THAI),
            Self::ScriptCommon => in_ranges(ch, SCRIPT_COMMON),
        }
    }
}

#[derive(Clone, Debug)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Surrogate,
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
    UnicodeProp { prop: UnicodeProp, negated: bool },
}

#[derive(Clone, Debug)]
struct SeqData {
    nodes: Vec<Node>,
    det: Vec<bool>,
}

#[derive(Clone, Debug)]
enum Node {
    Lit(char),
    Surrogate,
    Any,
    AnchorStart,
    AnchorEnd,
    WordBound,
    NonWordBound,
    Class { negated: bool, items: Vec<ClassItem> },
    Seq(SeqData),
    Alt(Vec<Node>),
    Group { index: usize, inner: Box<Node> },
    NonCap(Box<Node>),
    Lookahead { positive: bool, inner: Box<Node> },
    Lookbehind {
        positive: bool,
        inner: Box<Node>,
        min_len: usize,
        max_len: Option<usize>,
    },
    BackRef(usize),
    Repeat {
        inner: Box<Node>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        cap_start: usize,
        cap_end: usize,
        simple_atom: bool,
        deterministic: bool,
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
            depth: 0,
        };
        let mut root = p.parse_alt()?;
        if p.pos != chars.len() {
            return Err("unexpected ')' in regex".into());
        }
        analyze_node(&mut root);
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

    pub fn has_named_groups(&self) -> bool {
        !self.named_groups.is_empty()
    }

    pub fn exec_at(&self, input: &str, start_char: usize) -> Result<Option<RegexMatch>, String> {
        let chars: Vec<char> = input.chars().collect();
        self.exec_chars_at(&chars, start_char)
    }

    fn exec_chars_at(&self, chars: &[char], start_char: usize) -> Result<Option<RegexMatch>, String> {
        let mut budget = ExecBudget::new();
        self.exec_chars_at_with_budget(chars, start_char, &mut budget)
    }

    fn exec_chars_at_with_budget(
        &self,
        chars: &[char],
        start_char: usize,
        budget: &mut ExecBudget,
    ) -> Result<Option<RegexMatch>, String> {
        if start_char > chars.len() {
            return Ok(None);
        }
        let max_start = if self.flags.sticky {
            start_char
        } else {
            chars.len()
        };
        for start in start_char..=max_start {
            let mut caps: Vec<Option<(usize, usize)>> = vec![None; self.group_count + 1];
            caps[0] = Some((start, start));
            let mut matched_end = None;
            let hit = self.run_vm(
                &self.root,
                chars,
                start,
                &mut caps,
                None,
                budget,
                &mut matched_end,
            )?;
            debug_assert_eq!(budget.rec_depth, 0);
            if hit {
                if let Some(end) = matched_end {
                    let mut groups = Vec::with_capacity(self.group_count + 1);
                    groups.push(Some(slice_chars(chars, start, end)));
                    for cap in caps.iter().skip(1) {
                        groups.push(cap.map(|(s, e)| slice_chars(chars, s, e)));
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
        let chars: Vec<char> = input.chars().collect();
        let mut out = Vec::new();
        let mut budget = ExecBudget::new();
        let mut pos = 0usize;
        while pos <= chars.len() {
            match self.exec_chars_at_with_budget(&chars, pos, &mut budget)? {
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
        let mut budget = ExecBudget::new();
        let mut cursor = 0usize;
        let mut search_pos = 0usize;
        while search_pos <= chars.len() {
            match self.exec_chars_at_with_budget(&chars, search_pos, &mut budget)? {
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
        let mut budget = ExecBudget::new();
        let mut last_end = 0usize;
        let mut pos = 0usize;
        while pos <= chars.len() {
            if out.len() >= max_len {
                return Ok(out);
            }
            match self.exec_chars_at_with_budget(&chars, pos, &mut budget)? {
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

    fn match_deterministic(
        &self,
        mut node: &Node,
        chars: &[char],
        pos: usize,
        caps: &[Option<(usize, usize)>],
        budget: &mut ExecBudget,
    ) -> Result<Option<usize>, String> {
        while let Node::NonCap(inner) = node {
            budget.tick()?;
            node = inner;
        }
        match node {
            Node::Lit(target) => {
                budget.tick()?;
                if pos < chars.len() && char_eq(chars[pos], *target, self.flags.ignore_case) {
                    Ok(Some(pos + 1))
                } else {
                    Ok(None)
                }
            }
            Node::Surrogate => {
                budget.tick()?;
                Ok(None)
            }
            Node::Any => {
                budget.tick()?;
                if pos < chars.len() && (self.flags.dot_all || !is_line_terminator(chars[pos])) {
                    Ok(Some(pos + 1))
                } else {
                    Ok(None)
                }
            }
            Node::AnchorStart => {
                budget.tick()?;
                if pos == 0 || (self.flags.multiline && is_line_terminator(chars[pos - 1])) {
                    Ok(Some(pos))
                } else {
                    Ok(None)
                }
            }
            Node::AnchorEnd => {
                budget.tick()?;
                if pos == chars.len() || (self.flags.multiline && is_line_terminator(chars[pos])) {
                    Ok(Some(pos))
                } else {
                    Ok(None)
                }
            }
            Node::WordBound => {
                budget.tick()?;
                Ok(is_word_boundary(chars, pos).then_some(pos))
            }
            Node::NonWordBound => {
                budget.tick()?;
                Ok((!is_word_boundary(chars, pos)).then_some(pos))
            }
            Node::Class { negated, items } => {
                budget.tick()?;
                if pos < chars.len()
                    && match_class(chars[pos], items, *negated, self.flags.ignore_case, budget)?
                {
                    Ok(Some(pos + 1))
                } else {
                    Ok(None)
                }
            }
            Node::BackRef(idx) => {
                budget.tick()?;
                let Some(Some((s, e))) = caps.get(*idx).copied() else {
                    return Ok(Some(pos));
                };
                let len = e - s;
                if pos + len > chars.len() {
                    return Ok(None);
                }
                for i in 0..len {
                    budget.tick()?;
                    if !char_eq(chars[pos + i], chars[s + i], self.flags.ignore_case) {
                        return Ok(None);
                    }
                }
                Ok(Some(pos + len))
            }
            Node::Seq(seq) => {
                budget.tick()?;
                let mut cur = pos;
                for item in &seq.nodes {
                    let Some(next) = self.match_deterministic(item, chars, cur, caps, budget)?
                    else {
                        return Ok(None);
                    };
                    cur = next;
                }
                Ok(Some(cur))
            }
            Node::Alt(branches) => {
                budget.tick()?;
                for br in branches {
                    if let Some(next) = self.match_deterministic(br, chars, pos, caps, budget)? {
                        return Ok(Some(next));
                    }
                }
                Ok(None)
            }
            _ => {
                budget.tick()?;
                Ok(None)
            }
        }
    }

    fn advance_seq_deterministic(
        &self,
        seq: &SeqData,
        mut idx: usize,
        chars: &[char],
        mut pos: usize,
        caps: &[Option<(usize, usize)>],
        budget: &mut ExecBudget,
    ) -> Result<Option<(usize, usize)>, String> {
        while idx < seq.nodes.len() {
            if !seq.det[idx] {
                break;
            }
            budget.tick()?;
            let Some(next_pos) =
                self.match_deterministic(&seq.nodes[idx], chars, pos, caps, budget)?
            else {
                return Ok(None);
            };
            pos = next_pos;
            idx += 1;
        }
        Ok(Some((idx, pos)))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_vm<'a>(
        &'a self,
        start_node: &'a Node,
        chars: &[char],
        start_pos: usize,
        caps: &mut [Option<(usize, usize)>],
        assert_end: Option<usize>,
        budget: &mut ExecBudget,
        matched_end: &mut Option<usize>,
    ) -> Result<bool, String> {
        budget.enter()?;
        let res = self.run_vm_inner(
            start_node,
            chars,
            start_pos,
            caps,
            assert_end,
            budget,
            matched_end,
        );
        budget.leave();
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn run_vm_inner<'a>(
        &'a self,
        start_node: &'a Node,
        chars: &[char],
        start_pos: usize,
        caps: &mut [Option<(usize, usize)>],
        assert_end: Option<usize>,
        budget: &mut ExecBudget,
        matched_end: &mut Option<usize>,
    ) -> Result<bool, String> {
        let mut pos = start_pos;
        let mut cont: Vec<Cont<'a>> = Vec::new();
        if let Some(target) = assert_end {
            cont.push(Cont::AssertEnd(target));
        }
        let mut choices: Vec<Choice<'a>> = Vec::new();
        let mut cap_log: Vec<(usize, Option<(usize, usize)>)> = Vec::new();
        let mut cont_log: Vec<ContOp<'a>> = Vec::new();
        let mut state = Step::Node(start_node);

        loop {
            match state {
                Step::Node(mut node) => {
                    budget.tick()?;
                    while let Node::NonCap(inner) = node {
                        budget.tick()?;
                        node = inner;
                    }
                    match node {
                        Node::Lit(target) => {
                            if pos < chars.len()
                                && char_eq(chars[pos], *target, self.flags.ignore_case)
                            {
                                pos += 1;
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::Surrogate => {
                            state = Step::Backtrack;
                        }
                        Node::Any => {
                            if pos < chars.len()
                                && (self.flags.dot_all || !is_line_terminator(chars[pos]))
                            {
                                pos += 1;
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::AnchorStart => {
                            if pos == 0
                                || (self.flags.multiline && is_line_terminator(chars[pos - 1]))
                            {
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::AnchorEnd => {
                            if pos == chars.len()
                                || (self.flags.multiline && is_line_terminator(chars[pos]))
                            {
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::WordBound => {
                            if is_word_boundary(chars, pos) {
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::NonWordBound => {
                            if !is_word_boundary(chars, pos) {
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::Class { negated, items } => {
                            if pos < chars.len()
                                && match_class(
                                    chars[pos],
                                    items,
                                    *negated,
                                    self.flags.ignore_case,
                                    budget,
                                )?
                            {
                                pos += 1;
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::Seq(seq) => {
                            match self
                                .advance_seq_deterministic(seq, 0, chars, pos, caps, budget)?
                            {
                                None => state = Step::Backtrack,
                                Some((ci, new_pos)) => {
                                    pos = new_pos;
                                    if ci >= seq.nodes.len() {
                                        state = Step::Cont;
                                    } else {
                                        if ci + 1 < seq.nodes.len() {
                                            push_cont(
                                                &mut cont,
                                                &mut cont_log,
                                                !choices.is_empty(),
                                                Cont::Seq(seq, ci + 1),
                                            );
                                        }
                                        state = Step::Node(&seq.nodes[ci]);
                                    }
                                }
                            }
                        }
                        Node::Alt(branches) => {
                            if branches.is_empty() {
                                state = Step::Backtrack;
                            } else {
                                if branches.len() > 1 {
                                    choices.push(Choice {
                                        pos,
                                        cap_log_len: cap_log.len(),
                                        cont_log_len: cont_log.len(),
                                        action: ChoiceAction::Alt {
                                            branches,
                                            next_idx: 1,
                                        },
                                    });
                                }
                                state = Step::Node(&branches[0]);
                            }
                        }
                        Node::Group { index, inner } => {
                            let rec = !choices.is_empty();
                            set_cap(caps, &mut cap_log, rec, *index, Some((pos, pos)));
                            push_cont(&mut cont, &mut cont_log, rec, Cont::EndGroup(*index));
                            state = Step::Node(inner);
                        }
                        Node::NonCap(_) => unreachable!(),
                        Node::Lookahead { positive, inner } => {
                            let mut sub_caps = caps.to_vec();
                            let mut dummy_end = None;
                            let hit = self.run_vm(
                                inner,
                                chars,
                                pos,
                                &mut sub_caps,
                                None,
                                budget,
                                &mut dummy_end,
                            )?;
                            if hit == *positive {
                                if *positive {
                                    let rec = !choices.is_empty();
                                    for (idx, val) in sub_caps.into_iter().enumerate() {
                                        set_cap(caps, &mut cap_log, rec, idx, val);
                                    }
                                }
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::Lookbehind {
                            positive,
                            inner,
                            min_len,
                            max_len,
                        } => {
                            let (min_len, max_len) = (*min_len, *max_len);
                            let mut hit = false;
                            let mut winning_caps = None;
                            if min_len <= pos {
                                let max_s = pos - min_len;
                                let min_s = max_len.map_or(0, |m| pos.saturating_sub(m));
                                for s in min_s..=max_s {
                                    let mut sub_caps = caps.to_vec();
                                    let mut dummy_end = None;
                                    if self.run_vm(
                                        inner,
                                        chars,
                                        s,
                                        &mut sub_caps,
                                        Some(pos),
                                        budget,
                                        &mut dummy_end,
                                    )? {
                                        hit = true;
                                        winning_caps = Some(sub_caps);
                                        break;
                                    }
                                }
                            }
                            if hit == *positive {
                                if *positive {
                                    if let Some(sub_caps) = winning_caps {
                                        let rec = !choices.is_empty();
                                        for (idx, val) in sub_caps.into_iter().enumerate() {
                                            set_cap(caps, &mut cap_log, rec, idx, val);
                                        }
                                    }
                                }
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Node::BackRef(idx) => match caps.get(*idx).copied() {
                            Some(Some((s, e))) => {
                                let len = e - s;
                                if pos + len <= chars.len() {
                                    let mut matched = true;
                                    for i in 0..len {
                                        budget.tick()?;
                                        if !char_eq(
                                            chars[pos + i],
                                            chars[s + i],
                                            self.flags.ignore_case,
                                        ) {
                                            matched = false;
                                            break;
                                        }
                                    }
                                    if matched {
                                        pos += len;
                                        state = Step::Cont;
                                    } else {
                                        state = Step::Backtrack;
                                    }
                                } else {
                                    state = Step::Backtrack;
                                }
                            }
                            _ => {
                                state = Step::Cont;
                            }
                        },
                        Node::Repeat {
                            inner,
                            min,
                            max,
                            greedy,
                            cap_start,
                            cap_end,
                            simple_atom,
                            deterministic,
                        } => {
                            if *simple_atom {
                                let mut cur = pos;
                                let mut matched = 0usize;
                                let mut ok = true;
                                while matched < *min {
                                    budget.tick()?;
                                    if !self.matches_simple_atom(inner, chars, cur, budget)? {
                                        ok = false;
                                        break;
                                    }
                                    cur += 1;
                                    matched += 1;
                                }
                                if !ok {
                                    state = Step::Backtrack;
                                } else if *greedy {
                                    let min_pos = cur;
                                    while max.is_none_or(|m| matched < m) && cur < chars.len() {
                                        budget.tick()?;
                                        if self.matches_simple_atom(inner, chars, cur, budget)? {
                                            cur += 1;
                                            matched += 1;
                                        } else {
                                            break;
                                        }
                                    }
                                    if cur > min_pos && !cont.is_empty() {
                                        choices.push(Choice {
                                            pos: cur - 1,
                                            cap_log_len: cap_log.len(),
                                            cont_log_len: cont_log.len(),
                                            action: ChoiceAction::StepGreedy {
                                                min_pos,
                                                stride: 1,
                                            },
                                        });
                                    }
                                    pos = cur;
                                    state = Step::Cont;
                                } else {
                                    if max.is_none_or(|m| matched < m)
                                        && cur < chars.len()
                                        && self.matches_simple_atom(inner, chars, cur, budget)?
                                    {
                                        choices.push(Choice {
                                            pos: cur + 1,
                                            cap_log_len: cap_log.len(),
                                            cont_log_len: cont_log.len(),
                                            action: ChoiceAction::SimpleLazy {
                                                inner,
                                                matched: matched + 1,
                                                max: *max,
                                            },
                                        });
                                    }
                                    pos = cur;
                                    state = Step::Cont;
                                }
                            } else if *deterministic {
                                let mut cur = pos;
                                let mut matched = 0usize;
                                let mut ok = true;
                                while matched < *min {
                                    budget.tick()?;
                                    let Some(next) =
                                        self.match_deterministic(inner, chars, cur, caps, budget)?
                                    else {
                                        ok = false;
                                        break;
                                    };
                                    if next == cur {
                                        matched = *min;
                                        break;
                                    }
                                    cur = next;
                                    matched += 1;
                                }
                                if !ok {
                                    state = Step::Backtrack;
                                } else if *greedy {
                                    let min_pos = cur;
                                    let mut stride = 0usize;
                                    while max.is_none_or(|m| matched < m) {
                                        budget.tick()?;
                                        let Some(next) = self.match_deterministic(
                                            inner, chars, cur, caps, budget,
                                        )?
                                        else {
                                            break;
                                        };
                                        if next == cur {
                                            break;
                                        }
                                        stride = next - cur;
                                        cur = next;
                                        matched += 1;
                                    }
                                    if cur > min_pos && stride > 0 && !cont.is_empty() {
                                        choices.push(Choice {
                                            pos: cur - stride,
                                            cap_log_len: cap_log.len(),
                                            cont_log_len: cont_log.len(),
                                            action: ChoiceAction::StepGreedy { min_pos, stride },
                                        });
                                    }
                                    pos = cur;
                                    state = Step::Cont;
                                } else {
                                    if max.is_none_or(|m| matched < m) {
                                        choices.push(Choice {
                                            pos: cur,
                                            cap_log_len: cap_log.len(),
                                            cont_log_len: cont_log.len(),
                                            action: ChoiceAction::DetLazy {
                                                inner,
                                                matched,
                                                max: *max,
                                            },
                                        });
                                    }
                                    pos = cur;
                                    state = Step::Cont;
                                }
                            } else {
                                state = Step::Repeat {
                                    inner,
                                    min: *min,
                                    max: *max,
                                    greedy: *greedy,
                                    cap_start: *cap_start,
                                    cap_end: *cap_end,
                                    count: 0,
                                    start_pos: usize::MAX,
                                };
                            }
                        }
                    }
                }
                Step::Repeat {
                    inner,
                    min,
                    max,
                    greedy,
                    cap_start,
                    cap_end,
                    count,
                    start_pos,
                } => {
                    budget.tick()?;
                    if count > min && pos == start_pos {
                        state = Step::Backtrack;
                    } else if count < min {
                        let rec = !choices.is_empty();
                        clear_caps(caps, &mut cap_log, rec, cap_start, cap_end);
                        push_cont(
                            &mut cont,
                            &mut cont_log,
                            rec,
                            Cont::Repeat {
                                inner,
                                min,
                                max,
                                greedy,
                                cap_start,
                                cap_end,
                                count: count + 1,
                                start_pos: pos,
                            },
                        );
                        state = Step::Node(inner);
                    } else if max.is_some_and(|m| count >= m) {
                        state = Step::Cont;
                    } else if greedy {
                        choices.push(Choice {
                            pos,
                            cap_log_len: cap_log.len(),
                            cont_log_len: cont_log.len(),
                            action: ChoiceAction::Continue,
                        });
                        clear_caps(caps, &mut cap_log, true, cap_start, cap_end);
                        push_cont(
                            &mut cont,
                            &mut cont_log,
                            true,
                            Cont::Repeat {
                                inner,
                                min,
                                max,
                                greedy,
                                cap_start,
                                cap_end,
                                count: count + 1,
                                start_pos: pos,
                            },
                        );
                        state = Step::Node(inner);
                    } else {
                        choices.push(Choice {
                            pos,
                            cap_log_len: cap_log.len(),
                            cont_log_len: cont_log.len(),
                            action: ChoiceAction::RepeatOne {
                                inner,
                                min,
                                max,
                                cap_start,
                                cap_end,
                                count,
                            },
                        });
                        state = Step::Cont;
                    }
                }
                Step::Cont => {
                    budget.tick()?;
                    let Some(head) = pop_cont(&mut cont, &mut cont_log, !choices.is_empty()) else {
                        *matched_end = Some(pos);
                        return Ok(true);
                    };
                    match head {
                        Cont::Seq(seq, idx) => {
                            match self.advance_seq_deterministic(
                                seq, idx, chars, pos, caps, budget,
                            )? {
                                None => state = Step::Backtrack,
                                Some((ci, new_pos)) => {
                                    pos = new_pos;
                                    if ci >= seq.nodes.len() {
                                        state = Step::Cont;
                                    } else {
                                        if ci + 1 < seq.nodes.len() {
                                            push_cont(
                                                &mut cont,
                                                &mut cont_log,
                                                !choices.is_empty(),
                                                Cont::Seq(seq, ci + 1),
                                            );
                                        }
                                        state = Step::Node(&seq.nodes[ci]);
                                    }
                                }
                            }
                        }
                        Cont::EndGroup(index) => {
                            if let Some((s, _)) = caps[index] {
                                set_cap(
                                    caps,
                                    &mut cap_log,
                                    !choices.is_empty(),
                                    index,
                                    Some((s, pos)),
                                );
                            }
                            state = Step::Cont;
                        }
                        Cont::AssertEnd(target) => {
                            if pos == target {
                                state = Step::Cont;
                            } else {
                                state = Step::Backtrack;
                            }
                        }
                        Cont::Repeat {
                            inner,
                            min,
                            max,
                            greedy,
                            cap_start,
                            cap_end,
                            count,
                            start_pos,
                        } => {
                            state = Step::Repeat {
                                inner,
                                min,
                                max,
                                greedy,
                                cap_start,
                                cap_end,
                                count,
                                start_pos,
                            };
                        }
                    }
                }
                Step::Backtrack => {
                    budget.tick()?;
                    let Some(choice) = choices.pop() else {
                        return Ok(false);
                    };
                    while cap_log.len() > choice.cap_log_len {
                        let (idx, prev) = cap_log.pop().unwrap();
                        caps[idx] = prev;
                    }
                    while cont_log.len() > choice.cont_log_len {
                        match cont_log.pop().unwrap() {
                            ContOp::Pushed => {
                                cont.pop();
                            }
                            ContOp::Popped(c) => {
                                cont.push(c);
                            }
                        }
                    }
                    pos = choice.pos;
                    match choice.action {
                        ChoiceAction::Continue => {
                            state = Step::Cont;
                        }
                        ChoiceAction::Alt { branches, next_idx } => {
                            if next_idx + 1 < branches.len() {
                                choices.push(Choice {
                                    pos,
                                    cap_log_len: cap_log.len(),
                                    cont_log_len: cont_log.len(),
                                    action: ChoiceAction::Alt {
                                        branches,
                                        next_idx: next_idx + 1,
                                    },
                                });
                            }
                            state = Step::Node(&branches[next_idx]);
                        }
                        ChoiceAction::RepeatOne {
                            inner,
                            min,
                            max,
                            cap_start,
                            cap_end,
                            count,
                        } => {
                            let rec = !choices.is_empty();
                            clear_caps(caps, &mut cap_log, rec, cap_start, cap_end);
                            push_cont(
                                &mut cont,
                                &mut cont_log,
                                rec,
                                Cont::Repeat {
                                    inner,
                                    min,
                                    max,
                                    greedy: false,
                                    cap_start,
                                    cap_end,
                                    count: count + 1,
                                    start_pos: pos,
                                },
                            );
                            state = Step::Node(inner);
                        }
                        ChoiceAction::StepGreedy { min_pos, stride } => {
                            if pos > min_pos {
                                choices.push(Choice {
                                    pos: pos - stride,
                                    cap_log_len: cap_log.len(),
                                    cont_log_len: cont_log.len(),
                                    action: ChoiceAction::StepGreedy { min_pos, stride },
                                });
                            }
                            state = Step::Cont;
                        }
                        ChoiceAction::SimpleLazy {
                            inner,
                            matched,
                            max,
                        } => {
                            if max.is_none_or(|m| matched < m)
                                && pos < chars.len()
                                && self.matches_simple_atom(inner, chars, pos, budget)?
                            {
                                choices.push(Choice {
                                    pos: pos + 1,
                                    cap_log_len: cap_log.len(),
                                    cont_log_len: cont_log.len(),
                                    action: ChoiceAction::SimpleLazy {
                                        inner,
                                        matched: matched + 1,
                                        max,
                                    },
                                });
                            }
                            state = Step::Cont;
                        }
                        ChoiceAction::DetLazy {
                            inner,
                            matched,
                            max,
                        } => {
                            match self.match_deterministic(inner, chars, pos, caps, budget)? {
                                Some(next) if next != pos => {
                                    pos = next;
                                    let next_matched = matched + 1;
                                    if max.is_none_or(|m| next_matched < m) {
                                        choices.push(Choice {
                                            pos,
                                            cap_log_len: cap_log.len(),
                                            cont_log_len: cont_log.len(),
                                            action: ChoiceAction::DetLazy {
                                                inner,
                                                matched: next_matched,
                                                max,
                                            },
                                        });
                                    }
                                    state = Step::Cont;
                                }
                                _ => {
                                    state = Step::Backtrack;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn matches_simple_atom(
        &self,
        mut node: &Node,
        chars: &[char],
        pos: usize,
        budget: &mut ExecBudget,
    ) -> Result<bool, String> {
        if pos >= chars.len() {
            return Ok(false);
        }
        while let Node::NonCap(inner) = node {
            budget.tick()?;
            node = inner;
        }
        match node {
            Node::Lit(target) => Ok(char_eq(chars[pos], *target, self.flags.ignore_case)),
            Node::Surrogate => Ok(false),
            Node::Any => Ok(self.flags.dot_all || !is_line_terminator(chars[pos])),
            Node::Class { negated, items } => {
                match_class(chars[pos], items, *negated, self.flags.ignore_case, budget)
            }
            _ => Ok(false),
        }
    }
}

#[inline]
fn set_cap(
    caps: &mut [Option<(usize, usize)>],
    cap_log: &mut Vec<(usize, Option<(usize, usize)>)>,
    record: bool,
    idx: usize,
    val: Option<(usize, usize)>,
) {
    if caps[idx] != val {
        if record {
            cap_log.push((idx, caps[idx]));
        }
        caps[idx] = val;
    }
}

#[inline]
fn clear_caps(
    caps: &mut [Option<(usize, usize)>],
    cap_log: &mut Vec<(usize, Option<(usize, usize)>)>,
    record: bool,
    cap_start: usize,
    cap_end: usize,
) {
    if cap_start >= cap_end {
        return;
    }
    for (offset, slot) in caps[cap_start..cap_end].iter_mut().enumerate() {
        if let Some(prev) = slot.take() {
            if record {
                cap_log.push((cap_start + offset, Some(prev)));
            }
        }
    }
}

#[inline]
fn push_cont<'a>(
    cont: &mut Vec<Cont<'a>>,
    cont_log: &mut Vec<ContOp<'a>>,
    record: bool,
    item: Cont<'a>,
) {
    if record {
        cont_log.push(ContOp::Pushed);
    }
    cont.push(item);
}

#[inline]
fn pop_cont<'a>(
    cont: &mut Vec<Cont<'a>>,
    cont_log: &mut Vec<ContOp<'a>>,
    record: bool,
) -> Option<Cont<'a>> {
    let item = cont.pop()?;
    if record {
        cont_log.push(ContOp::Popped(item));
    }
    Some(item)
}

enum Step<'a> {
    Node(&'a Node),
    Repeat {
        inner: &'a Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        cap_start: usize,
        cap_end: usize,
        count: usize,
        start_pos: usize,
    },
    Cont,
    Backtrack,
}

#[derive(Clone, Copy)]
enum Cont<'a> {
    Seq(&'a SeqData, usize),
    EndGroup(usize),
    AssertEnd(usize),
    Repeat {
        inner: &'a Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        cap_start: usize,
        cap_end: usize,
        count: usize,
        start_pos: usize,
    },
}

enum ContOp<'a> {
    Pushed,
    Popped(Cont<'a>),
}

enum ChoiceAction<'a> {
    Continue,
    Alt {
        branches: &'a [Node],
        next_idx: usize,
    },
    RepeatOne {
        inner: &'a Node,
        min: usize,
        max: Option<usize>,
        cap_start: usize,
        cap_end: usize,
        count: usize,
    },
    StepGreedy {
        min_pos: usize,
        stride: usize,
    },
    SimpleLazy {
        inner: &'a Node,
        matched: usize,
        max: Option<usize>,
    },
    DetLazy {
        inner: &'a Node,
        matched: usize,
        max: Option<usize>,
    },
}

struct Choice<'a> {
    pos: usize,
    cap_log_len: usize,
    cont_log_len: usize,
    action: ChoiceAction<'a>,
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    group_count: usize,
    named_groups: Vec<(String, usize)>,
    depth: usize,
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
            let cap_start = self.group_count + 1;
            let atom = self.parse_atom()?;
            let cap_end = self.group_count + 1;
            let quant = self.parse_quantifier(&atom, cap_start, cap_end)?;
            items.push(quant);
        }
        if items.len() == 1 {
            Ok(items.pop().unwrap())
        } else {
            Ok(Node::Seq(SeqData {
                nodes: items,
                det: Vec::new(),
            }))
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
        self.depth += 1;
        if self.depth > MAX_REGEX_DEPTH {
            self.depth -= 1;
            return Err("regex nesting too deep".into());
        }
        let res = self.parse_group_inner();
        self.depth -= 1;
        res
    }

    fn parse_group_inner(&mut self) -> Result<Node, String> {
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
                    match self.peek() {
                        Some('=') => {
                            self.pos += 1;
                            let inner = self.parse_alt()?;
                            self.expect(')')?;
                            Ok(Node::Lookbehind {
                                positive: true,
                                inner: Box::new(inner),
                                min_len: 0,
                                max_len: Some(0),
                            })
                        }
                        Some('!') => {
                            self.pos += 1;
                            let inner = self.parse_alt()?;
                            self.expect(')')?;
                            Ok(Node::Lookbehind {
                                positive: false,
                                inner: Box::new(inner),
                                min_len: 0,
                                max_len: Some(0),
                            })
                        }
                        _ => {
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
                    }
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
            'p' | 'P' => {
                let item = self.parse_unicode_prop(ch == 'P')?;
                Ok(Node::Class {
                    negated: false,
                    items: vec![item],
                })
            }
            'k' if self.peek() == Some('<') => {
                self.pos += 1;
                let mut name = String::new();
                let mut closed = false;
                while let Some(c) = self.next() {
                    if c == '>' {
                        closed = true;
                        break;
                    }
                    name.push(c);
                }
                if !closed || name.is_empty() {
                    return Err("invalid named backreference".into());
                }
                if let Some(&(_, idx)) = self.named_groups.iter().find(|(n, _)| n == &name) {
                    Ok(Node::BackRef(idx))
                } else {
                    Err(format!("unknown named capture group '{name}'"))
                }
            }
            '1'..='9' => {
                let mut num = (ch as u8 - b'0') as usize;
                while let Some(d @ '0'..='9') = self.peek() {
                    let cand = num * 10 + (d as u8 - b'0') as usize;
                    if cand <= self.group_count {
                        num = cand;
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(Node::BackRef(num))
            }
            other => {
                let cp = self.decode_code_escape(other)?;
                if (0xD800..=0xDFFF).contains(&cp) {
                    Ok(Node::Surrogate)
                } else {
                    Ok(Node::Lit(char::from_u32(cp).ok_or_else(|| "invalid code point".to_string())?))
                }
            }
        }
    }

    fn decode_code_escape(&mut self, ch: char) -> Result<u32, String> {
        match ch {
            'n' => Ok('\n' as u32),
            'r' => Ok('\r' as u32),
            't' => Ok('\t' as u32),
            'f' => Ok(0x0C),
            'v' => Ok(0x0B),
            '0' => Ok(0),
            'x' => Ok(self.parse_hex_lenient(2, 'x')),
            'u' => {
                if self.peek() == Some('{') {
                    let save = self.pos;
                    self.pos += 1;
                    let mut val = 0u32;
                    let mut any = false;
                    let mut closed = false;
                    let mut valid = true;
                    while let Some(c) = self.next() {
                        if c == '}' {
                            closed = true;
                            break;
                        }
                        match c.to_digit(16) {
                            Some(d) => {
                                val = val.saturating_mul(16).saturating_add(d);
                                any = true;
                            }
                            None => {
                                valid = false;
                                break;
                            }
                        }
                    }
                    if !valid || !any || !closed {
                        self.pos = save;
                        return Ok('u' as u32);
                    }
                    if val > 0x10FFFF {
                        return Err("invalid code point".into());
                    }
                    Ok(val)
                } else {
                    Ok(self.parse_hex_lenient(4, 'u'))
                }
            }
            other => Ok(other as u32),
        }
    }

    fn parse_hex_lenient(&mut self, digits: usize, fallback: char) -> u32 {
        if self.pos + digits > self.chars.len() {
            return fallback as u32;
        }
        let mut val = 0u32;
        for i in 0..digits {
            let Some(d) = self.chars[self.pos + i].to_digit(16) else {
                return fallback as u32;
            };
            val = val * 16 + d;
        }
        self.pos += digits;
        val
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
                    'p' | 'P' => items.push(self.parse_unicode_prop(esc == 'P')?),
                    'b' => self.push_class_cp_or_range(0x08, &mut items)?,
                    other => {
                        let cp = self.decode_code_escape(other)?;
                        self.push_class_cp_or_range(cp, &mut items)?;
                    }
                }
            } else {
                self.push_class_cp_or_range(ch as u32, &mut items)?;
            }
        }
        Err("unterminated character class".into())
    }

    fn parse_unicode_prop(&mut self, negated: bool) -> Result<ClassItem, String> {
        if self.next() != Some('{') {
            return Err("expected '{' after \\p or \\P".into());
        }
        let mut raw = String::new();
        let mut closed = false;
        while let Some(c) = self.next() {
            if c == '}' {
                closed = true;
                break;
            }
            raw.push(c);
        }
        if !closed {
            return Err("unterminated \\p{...} escape".into());
        }
        let prop = UnicodeProp::parse(&raw)?;
        Ok(ClassItem::UnicodeProp { prop, negated })
    }

    fn push_class_cp_or_range(&mut self, start: u32, items: &mut Vec<ClassItem>) -> Result<(), String> {
        let is_class_escape_after_dash = self.chars.get(self.pos + 1) == Some(&'\\')
            && matches!(
                self.chars.get(self.pos + 2),
                Some('d' | 'D' | 'w' | 'W' | 's' | 'S' | 'p' | 'P')
            );
        if self.peek() == Some('-')
            && !is_class_escape_after_dash
            && self.chars.get(self.pos + 1).is_some_and(|&c| c != ']')
        {
            self.pos += 1;
            let raw = self.next().ok_or("unterminated range")?;
            let end = if raw == '\\' {
                let e = self.next().ok_or("unterminated escape in range")?;
                if e == 'b' {
                    0x08
                } else {
                    self.decode_code_escape(e)?
                }
            } else {
                raw as u32
            };
            if start > end {
                return Err("range out of order in character class".into());
            }
            push_cp_range(start, end, items);
        } else if (0xD800..=0xDFFF).contains(&start) {
            items.push(ClassItem::Surrogate);
        } else {
            items.push(ClassItem::Single(
                char::from_u32(start).ok_or_else(|| "invalid code point".to_string())?,
            ));
        }
        Ok(())
    }

    fn parse_quantifier(
        &mut self,
        atom: &Node,
        cap_start: usize,
        cap_end: usize,
    ) -> Result<Node, String> {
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
            cap_start,
            cap_end,
            simple_atom: false,
            deterministic: false,
        })
    }

    fn try_parse_brace_quant(&mut self) -> Option<(usize, Option<usize>)> {
        let save = self.pos;
        self.pos += 1;
        let Some(lo) = self.read_uint() else {
            self.pos = save;
            return None;
        };
        let hi = match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some(lo)
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    None
                } else {
                    let Some(h) = self.read_uint() else {
                        self.pos = save;
                        return None;
                    };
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

#[derive(Clone, Copy)]
struct NodeMeta {
    simple_atom: bool,
    det_len: Option<Option<usize>>,
    min_len: usize,
    max_len: Option<usize>,
}

fn analyze_node(node: &mut Node) -> NodeMeta {
    match node {
        Node::Lit(_) | Node::Surrogate | Node::Any | Node::Class { .. } => NodeMeta {
            simple_atom: true,
            det_len: Some(Some(1)),
            min_len: 1,
            max_len: Some(1),
        },
        Node::AnchorStart | Node::AnchorEnd | Node::WordBound | Node::NonWordBound => NodeMeta {
            simple_atom: false,
            det_len: Some(Some(0)),
            min_len: 0,
            max_len: Some(0),
        },
        Node::BackRef(_) => NodeMeta {
            simple_atom: false,
            det_len: Some(None),
            min_len: 0,
            max_len: None,
        },
        Node::NonCap(inner) => analyze_node(inner),
        Node::Seq(seq) => {
            seq.det.clear();
            seq.det.reserve(seq.nodes.len());
            let mut det_total: Option<Option<usize>> = Some(Some(0));
            let mut lo = 0usize;
            let mut hi = Some(0usize);
            for child in &mut seq.nodes {
                let cm = analyze_node(child);
                seq.det.push(cm.det_len.is_some());
                det_total = match (det_total, cm.det_len) {
                    (Some(a), Some(b)) => Some(a.zip(b).and_then(|(x, y)| x.checked_add(y))),
                    _ => None,
                };
                lo = lo.saturating_add(cm.min_len);
                hi = hi.zip(cm.max_len).and_then(|(a, b)| a.checked_add(b));
            }
            NodeMeta {
                simple_atom: false,
                det_len: det_total,
                min_len: lo,
                max_len: hi,
            }
        }
        Node::Alt(branches) => {
            if branches.is_empty() {
                return NodeMeta {
                    simple_atom: false,
                    det_len: Some(Some(0)),
                    min_len: 0,
                    max_len: Some(0),
                };
            }
            let mut fixed: Option<usize> = None;
            let mut det_ok = true;
            let mut min_lo = usize::MAX;
            let mut max_hi = Some(0usize);
            for (i, b) in branches.iter_mut().enumerate() {
                let bm = analyze_node(b);
                if det_ok {
                    match bm.det_len {
                        Some(Some(len)) => {
                            if i == 0 {
                                fixed = Some(len);
                            } else if fixed != Some(len) {
                                det_ok = false;
                            }
                        }
                        _ => {
                            det_ok = false;
                        }
                    }
                }
                min_lo = min_lo.min(bm.min_len);
                max_hi = max_hi.zip(bm.max_len).map(|(a, c)| a.max(c));
            }
            NodeMeta {
                simple_atom: false,
                det_len: if det_ok { Some(fixed) } else { None },
                min_len: min_lo,
                max_len: max_hi,
            }
        }
        Node::Group { inner, .. } => {
            let im = analyze_node(inner);
            NodeMeta {
                simple_atom: false,
                det_len: None,
                min_len: im.min_len,
                max_len: im.max_len,
            }
        }
        Node::Lookahead { inner, .. } => {
            analyze_node(inner);
            NodeMeta {
                simple_atom: false,
                det_len: None,
                min_len: 0,
                max_len: Some(0),
            }
        }
        Node::Lookbehind {
            inner,
            min_len,
            max_len,
            ..
        } => {
            let im = analyze_node(inner);
            *min_len = im.min_len;
            *max_len = im.max_len;
            NodeMeta {
                simple_atom: false,
                det_len: None,
                min_len: 0,
                max_len: Some(0),
            }
        }
        Node::Repeat {
            inner,
            min,
            max,
            simple_atom,
            deterministic,
            ..
        } => {
            let im = analyze_node(inner);
            *simple_atom = im.simple_atom;
            *deterministic = im.det_len.is_some();
            let lo = im.min_len.saturating_mul(*min);
            let hi = match (im.max_len, *max) {
                (Some(h), Some(m)) => h.checked_mul(m),
                _ => None,
            };
            NodeMeta {
                simple_atom: false,
                det_len: None,
                min_len: lo,
                max_len: hi,
            }
        }
    }
}

fn push_cp_range(start: u32, end: u32, items: &mut Vec<ClassItem>) {
    if start <= 0xD7FF {
        let hi = end.min(0xD7FF);
        if let (Some(lo_c), Some(hi_c)) = (char::from_u32(start), char::from_u32(hi)) {
            items.push(ClassItem::Range(lo_c, hi_c));
        }
    }
    if start <= 0xDFFF && end >= 0xD800 {
        items.push(ClassItem::Surrogate);
    }
    if end >= 0xE000 {
        let lo = start.max(0xE000);
        if let (Some(lo_c), Some(hi_c)) = (char::from_u32(lo), char::from_u32(end)) {
            items.push(ClassItem::Range(lo_c, hi_c));
        }
    }
}

fn in_ranges(ch: char, ranges: &[(u32, u32)]) -> bool {
    let cp = ch as u32;
    ranges
        .binary_search_by(|&(lo, hi)| {
            if cp < lo {
                std::cmp::Ordering::Greater
            } else if cp > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn is_private_use(ch: char) -> bool {
    matches!(
        ch as u32,
        0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD
    )
}

fn is_id_start(ch: char) -> bool {
    (ch.is_alphabetic() && !in_ranges(ch, CAT_M) && !in_ranges(ch, ID_START_SUB))
        || in_ranges(ch, ID_START_ADD)
}

fn is_id_continue(ch: char) -> bool {
    is_id_start(ch)
        || (in_ranges(ch, CAT_M) && !in_ranges(ch, CAT_ME))
        || in_ranges(ch, CAT_ND)
        || in_ranges(ch, CAT_PC)
        || in_ranges(ch, ID_CONT_ADD)
}

const ID_START_ADD: &[(u32, u32)] = &[
    (0x1885, 0x1886), (0x2118, 0x2118), (0x212E, 0x212E), (0x309B, 0x309C),
];
const ID_START_SUB: &[(u32, u32)] = &[
    (0x24B6, 0x24E9), (0x2E2F, 0x2E2F), (0x1F130, 0x1F149), (0x1F150, 0x1F169), (0x1F170, 0x1F189),
];
const ID_CONT_ADD: &[(u32, u32)] = &[
    (0x00B7, 0x00B7), (0x0387, 0x0387), (0x1369, 0x1371), (0x19DA, 0x19DA), (0x200C, 0x200D), (0x30FB, 0x30FB),
    (0xFF65, 0xFF65),
];
const CAT_ME: &[(u32, u32)] = &[
    (0x0488, 0x0489), (0x1ABE, 0x1ABE), (0x20DD, 0x20E0), (0x20E2, 0x20E4), (0xA670, 0xA672),
];
const CAT_PC: &[(u32, u32)] = &[
    (0x005F, 0x005F), (0x203F, 0x2040), (0x2054, 0x2054), (0xFE33, 0xFE34), (0xFE4D, 0xFE4F), (0xFF3F, 0xFF3F),
];
const CAT_PD: &[(u32, u32)] = &[
    (0x002D, 0x002D), (0x058A, 0x058A), (0x05BE, 0x05BE), (0x1400, 0x1400), (0x1806, 0x1806), (0x2010, 0x2015),
    (0x2E17, 0x2E17), (0x2E1A, 0x2E1A), (0x2E3A, 0x2E3B), (0x2E40, 0x2E40), (0x2E5D, 0x2E5D), (0x301C, 0x301C),
    (0x3030, 0x3030), (0x30A0, 0x30A0), (0xFE31, 0xFE32), (0xFE58, 0xFE58), (0xFE63, 0xFE63), (0xFF0D, 0xFF0D),
    (0x10D6E, 0x10D6E), (0x10EAD, 0x10EAD),
];
const CAT_PO: &[(u32, u32)] = &[
    (0x0021, 0x0023), (0x0025, 0x0027), (0x002A, 0x002A), (0x002C, 0x002C), (0x002E, 0x002F), (0x003A, 0x003B),
    (0x003F, 0x0040), (0x005C, 0x005C), (0x00A1, 0x00A1), (0x00A7, 0x00A7), (0x00B6, 0x00B7), (0x00BF, 0x00BF),
    (0x037E, 0x037E), (0x0387, 0x0387), (0x055A, 0x055F), (0x0589, 0x0589), (0x05C0, 0x05C0), (0x05C3, 0x05C3),
    (0x05C6, 0x05C6), (0x05F3, 0x05F4), (0x0609, 0x060A), (0x060C, 0x060D), (0x061B, 0x061B), (0x061D, 0x061F),
    (0x066A, 0x066D), (0x06D4, 0x06D4), (0x0700, 0x070D), (0x07F7, 0x07F9), (0x0830, 0x083E), (0x085E, 0x085E),
    (0x0964, 0x0965), (0x0970, 0x0970), (0x09FD, 0x09FD), (0x0A76, 0x0A76), (0x0AF0, 0x0AF0), (0x0C77, 0x0C77),
    (0x0C84, 0x0C84), (0x0DF4, 0x0DF4), (0x0E4F, 0x0E4F), (0x0E5A, 0x0E5B), (0x0F04, 0x0F12), (0x0F14, 0x0F14),
    (0x0F85, 0x0F85), (0x0FD0, 0x0FD4), (0x0FD9, 0x0FDA), (0x104A, 0x104F), (0x10FB, 0x10FB), (0x1360, 0x1368),
    (0x166E, 0x166E), (0x16EB, 0x16ED), (0x1735, 0x1736), (0x17D4, 0x17D6), (0x17D8, 0x17DA), (0x1800, 0x1805),
    (0x1807, 0x180A), (0x1944, 0x1945), (0x1A1E, 0x1A1F), (0x1AA0, 0x1AA6), (0x1AA8, 0x1AAD), (0x1B4E, 0x1B4F),
    (0x1B5A, 0x1B60), (0x1B7D, 0x1B7F), (0x1BFC, 0x1BFF), (0x1C3B, 0x1C3F), (0x1C7E, 0x1C7F), (0x1CC0, 0x1CC7),
    (0x1CD3, 0x1CD3), (0x2016, 0x2017), (0x2020, 0x2027), (0x2030, 0x2038), (0x203B, 0x203E), (0x2041, 0x2043),
    (0x2047, 0x2051), (0x2053, 0x2053), (0x2055, 0x205E), (0x2CF9, 0x2CFC), (0x2CFE, 0x2CFF), (0x2D70, 0x2D70),
    (0x2E00, 0x2E01), (0x2E06, 0x2E08), (0x2E0B, 0x2E0B), (0x2E0E, 0x2E16), (0x2E18, 0x2E19), (0x2E1B, 0x2E1B),
    (0x2E1E, 0x2E1F), (0x2E2A, 0x2E2E), (0x2E30, 0x2E39), (0x2E3C, 0x2E3F), (0x2E41, 0x2E41), (0x2E43, 0x2E4F),
    (0x2E52, 0x2E54), (0x3001, 0x3003), (0x303D, 0x303D), (0x30FB, 0x30FB), (0xA4FE, 0xA4FF), (0xA60D, 0xA60F),
    (0xA673, 0xA673), (0xA67E, 0xA67E), (0xA6F2, 0xA6F7), (0xA874, 0xA877), (0xA8CE, 0xA8CF), (0xA8F8, 0xA8FA),
    (0xA8FC, 0xA8FC), (0xA92E, 0xA92F), (0xA95F, 0xA95F), (0xA9C1, 0xA9CD), (0xA9DE, 0xA9DF), (0xAA5C, 0xAA5F),
    (0xAADE, 0xAADF), (0xAAF0, 0xAAF1), (0xABEB, 0xABEB), (0xFE10, 0xFE16), (0xFE19, 0xFE19), (0xFE30, 0xFE30),
    (0xFE45, 0xFE46), (0xFE49, 0xFE4C), (0xFE50, 0xFE52), (0xFE54, 0xFE57), (0xFE5F, 0xFE61), (0xFE68, 0xFE68),
    (0xFE6A, 0xFE6B), (0xFF01, 0xFF03), (0xFF05, 0xFF07), (0xFF0A, 0xFF0A), (0xFF0C, 0xFF0C), (0xFF0E, 0xFF0F),
    (0xFF1A, 0xFF1B), (0xFF1F, 0xFF20), (0xFF3C, 0xFF3C), (0xFF61, 0xFF61), (0xFF64, 0xFF65), (0x10100, 0x10102),
    (0x1039F, 0x1039F), (0x103D0, 0x103D0), (0x1056F, 0x1056F), (0x10857, 0x10857), (0x1091F, 0x1091F),
    (0x1093F, 0x1093F), (0x10A50, 0x10A58), (0x10A7F, 0x10A7F), (0x10AF0, 0x10AF6), (0x10B39, 0x10B3F),
    (0x10B99, 0x10B9C), (0x10ED0, 0x10ED0), (0x10F55, 0x10F59), (0x10F86, 0x10F89), (0x11047, 0x1104D),
    (0x110BB, 0x110BC), (0x110BE, 0x110C1), (0x11140, 0x11143), (0x11174, 0x11175), (0x111C5, 0x111C8),
    (0x111CD, 0x111CD), (0x111DB, 0x111DB), (0x111DD, 0x111DF), (0x11238, 0x1123D), (0x112A9, 0x112A9),
    (0x113D4, 0x113D5), (0x113D7, 0x113D8), (0x1144B, 0x1144F), (0x1145A, 0x1145B), (0x1145D, 0x1145D),
    (0x114C6, 0x114C6), (0x115C1, 0x115D7), (0x11641, 0x11643), (0x11660, 0x1166C), (0x116B9, 0x116B9),
    (0x1173C, 0x1173E), (0x1183B, 0x1183B), (0x11944, 0x11946), (0x119E2, 0x119E2), (0x11A3F, 0x11A46),
    (0x11A9A, 0x11A9C), (0x11A9E, 0x11AA2), (0x11B00, 0x11B09), (0x11BE1, 0x11BE1), (0x11C41, 0x11C45),
    (0x11C70, 0x11C71), (0x11EF7, 0x11EF8), (0x11F43, 0x11F4F), (0x11FFF, 0x11FFF), (0x12470, 0x12474),
    (0x12FF1, 0x12FF2), (0x16A6E, 0x16A6F), (0x16AF5, 0x16AF5), (0x16B37, 0x16B3B), (0x16B44, 0x16B44),
    (0x16D6D, 0x16D6F), (0x16E97, 0x16E9A), (0x16FE2, 0x16FE2), (0x1BC9F, 0x1BC9F), (0x1DA87, 0x1DA8B),
    (0x1E5FF, 0x1E5FF), (0x1E95E, 0x1E95F),
];
const CAT_SC: &[(u32, u32)] = &[
    (0x0024, 0x0024), (0x00A2, 0x00A5), (0x058F, 0x058F), (0x060B, 0x060B), (0x07FE, 0x07FF), (0x09F2, 0x09F3),
    (0x09FB, 0x09FB), (0x0AF1, 0x0AF1), (0x0BF9, 0x0BF9), (0x0E3F, 0x0E3F), (0x17DB, 0x17DB), (0x20A0, 0x20C1),
    (0xA838, 0xA838), (0xFDFC, 0xFDFC), (0xFE69, 0xFE69), (0xFF04, 0xFF04), (0xFFE0, 0xFFE1), (0xFFE5, 0xFFE6),
    (0x11FDD, 0x11FE0), (0x1E2FF, 0x1E2FF), (0x1ECB0, 0x1ECB0),
];
const CAT_MC_ME: &[(u32, u32)] = &[
    (0x0488, 0x0489), (0x0903, 0x0903), (0x093B, 0x093B), (0x093E, 0x0940), (0x0949, 0x094C), (0x094E, 0x094F),
    (0x0982, 0x0983), (0x09BE, 0x09C0), (0x09C7, 0x09C8), (0x09CB, 0x09CC), (0x09D7, 0x09D7), (0x0A03, 0x0A03),
    (0x0A3E, 0x0A40), (0x0A83, 0x0A83), (0x0ABE, 0x0AC0), (0x0AC9, 0x0AC9), (0x0ACB, 0x0ACC), (0x0B02, 0x0B03),
    (0x0B3E, 0x0B3E), (0x0B40, 0x0B40), (0x0B47, 0x0B48), (0x0B4B, 0x0B4C), (0x0B57, 0x0B57), (0x0BBE, 0x0BBF),
    (0x0BC1, 0x0BC2), (0x0BC6, 0x0BC8), (0x0BCA, 0x0BCC), (0x0BD7, 0x0BD7), (0x0C01, 0x0C03), (0x0C41, 0x0C44),
    (0x0C82, 0x0C83), (0x0CBE, 0x0CBE), (0x0CC0, 0x0CC4), (0x0CC7, 0x0CC8), (0x0CCA, 0x0CCB), (0x0CD5, 0x0CD6),
    (0x0CF3, 0x0CF3), (0x0D02, 0x0D03), (0x0D3E, 0x0D40), (0x0D46, 0x0D48), (0x0D4A, 0x0D4C), (0x0D57, 0x0D57),
    (0x0D82, 0x0D83), (0x0DCF, 0x0DD1), (0x0DD8, 0x0DDF), (0x0DF2, 0x0DF3), (0x0F3E, 0x0F3F), (0x0F7F, 0x0F7F),
    (0x102B, 0x102C), (0x1031, 0x1031), (0x1038, 0x1038), (0x103B, 0x103C), (0x1056, 0x1057), (0x1062, 0x1064),
    (0x1067, 0x106D), (0x1083, 0x1084), (0x1087, 0x108C), (0x108F, 0x108F), (0x109A, 0x109C), (0x1715, 0x1715),
    (0x1734, 0x1734), (0x17B6, 0x17B6), (0x17BE, 0x17C5), (0x17C7, 0x17C8), (0x1923, 0x1926), (0x1929, 0x192B),
    (0x1930, 0x1931), (0x1933, 0x1938), (0x1A19, 0x1A1A), (0x1A55, 0x1A55), (0x1A57, 0x1A57), (0x1A61, 0x1A61),
    (0x1A63, 0x1A64), (0x1A6D, 0x1A72), (0x1ABE, 0x1ABE), (0x1B04, 0x1B04), (0x1B35, 0x1B35), (0x1B3B, 0x1B3B),
    (0x1B3D, 0x1B41), (0x1B43, 0x1B44), (0x1B82, 0x1B82), (0x1BA1, 0x1BA1), (0x1BA6, 0x1BA7), (0x1BAA, 0x1BAA),
    (0x1BE7, 0x1BE7), (0x1BEA, 0x1BEC), (0x1BEE, 0x1BEE), (0x1BF2, 0x1BF3), (0x1C24, 0x1C2B), (0x1C34, 0x1C35),
    (0x1CE1, 0x1CE1), (0x1CF7, 0x1CF7), (0x20DD, 0x20E0), (0x20E2, 0x20E4), (0x302E, 0x302F), (0xA670, 0xA672),
    (0xA823, 0xA824), (0xA827, 0xA827), (0xA880, 0xA881), (0xA8B4, 0xA8C3), (0xA952, 0xA953), (0xA983, 0xA983),
    (0xA9B4, 0xA9B5), (0xA9BA, 0xA9BB), (0xA9BE, 0xA9C0), (0xAA2F, 0xAA30), (0xAA33, 0xAA34), (0xAA4D, 0xAA4D),
    (0xAA7B, 0xAA7B), (0xAA7D, 0xAA7D), (0xAAEB, 0xAAEB), (0xAAEE, 0xAAEF), (0xAAF5, 0xAAF5), (0xABE3, 0xABE4),
    (0xABE6, 0xABE7), (0xABE9, 0xABEA), (0xABEC, 0xABEC), (0x11000, 0x11000), (0x11002, 0x11002),
    (0x11082, 0x11082), (0x110B0, 0x110B2), (0x110B7, 0x110B8), (0x1112C, 0x1112C), (0x11145, 0x11146),
    (0x11182, 0x11182), (0x111B3, 0x111B5), (0x111BF, 0x111C0), (0x111CE, 0x111CE), (0x1122C, 0x1122E),
    (0x11232, 0x11233), (0x11235, 0x11235), (0x112E0, 0x112E2), (0x11302, 0x11303), (0x1133E, 0x1133F),
    (0x11341, 0x11344), (0x11347, 0x11348), (0x1134B, 0x1134D), (0x11357, 0x11357), (0x11362, 0x11363),
    (0x11435, 0x11437), (0x11440, 0x11441), (0x11445, 0x11445), (0x114B0, 0x114B2), (0x114B9, 0x114B9),
    (0x114BB, 0x114BE), (0x114C1, 0x114C1), (0x115AF, 0x115B1), (0x115B8, 0x115BB), (0x115BE, 0x115BE),
    (0x11630, 0x11632), (0x1163B, 0x1163C), (0x1163E, 0x1163E), (0x116AC, 0x116AC), (0x116AE, 0x116AF),
    (0x116B6, 0x116B6), (0x11720, 0x11721), (0x11726, 0x11726), (0x1182C, 0x1182E), (0x11838, 0x11838),
    (0x11930, 0x11935), (0x11937, 0x11938), (0x1193D, 0x1193D), (0x11940, 0x11940), (0x11942, 0x11942),
    (0x119D1, 0x119D3), (0x119DC, 0x119DF), (0x119E4, 0x119E4), (0x11A39, 0x11A39), (0x11A57, 0x11A58),
    (0x11A97, 0x11A97), (0x11C2F, 0x11C2F), (0x11C3E, 0x11C3E), (0x11CA9, 0x11CA9), (0x11CB1, 0x11CB1),
    (0x11CB4, 0x11CB4), (0x11D8A, 0x11D8E), (0x11D93, 0x11D94), (0x11D96, 0x11D96), (0x11EF5, 0x11EF6),
    (0x11F03, 0x11F03), (0x11F34, 0x11F35), (0x11F3E, 0x11F3F), (0x11F41, 0x11F41), (0x16F51, 0x16F87),
    (0x16FF0, 0x16FF1), (0x1D165, 0x1D166), (0x1D16D, 0x1D172),
];
const EXT_PICTOGRAPHIC: &[(u32, u32)] = &[
    (0x00A9, 0x00A9), (0x00AE, 0x00AE), (0x203C, 0x203C), (0x2049, 0x2049), (0x2122, 0x2122), (0x2139, 0x2139),
    (0x2194, 0x2199), (0x21A9, 0x21AA), (0x231A, 0x231B), (0x2328, 0x2328), (0x23CF, 0x23CF), (0x23E9, 0x23F3),
    (0x23F8, 0x23FA), (0x24C2, 0x24C2), (0x25AA, 0x25AB), (0x25B6, 0x25B6), (0x25C0, 0x25C0), (0x25FB, 0x25FE),
    (0x2600, 0x2604), (0x260E, 0x260E), (0x2611, 0x2611), (0x2614, 0x2615), (0x2618, 0x2618), (0x261D, 0x261D),
    (0x2620, 0x2620), (0x2622, 0x2623), (0x2626, 0x2626), (0x262A, 0x262A), (0x262E, 0x262F), (0x2638, 0x263A),
    (0x2640, 0x2640), (0x2642, 0x2642), (0x2648, 0x2653), (0x265F, 0x2660), (0x2663, 0x2663), (0x2665, 0x2666),
    (0x2668, 0x2668), (0x267B, 0x267B), (0x267E, 0x267F), (0x2692, 0x2697), (0x2699, 0x2699), (0x269B, 0x269C),
    (0x26A0, 0x26A1), (0x26A7, 0x26A7), (0x26AA, 0x26AB), (0x26B0, 0x26B1), (0x26BD, 0x26BE), (0x26C4, 0x26C5),
    (0x26C8, 0x26C8), (0x26CE, 0x26CF), (0x26D1, 0x26D1), (0x26D3, 0x26D4), (0x26E9, 0x26EA), (0x26F0, 0x26F5),
    (0x26F7, 0x26FA), (0x26FD, 0x26FD), (0x2702, 0x2702), (0x2705, 0x2705), (0x2708, 0x270D), (0x270F, 0x270F),
    (0x2712, 0x2712), (0x2714, 0x2714), (0x2716, 0x2716), (0x271D, 0x271D), (0x2721, 0x2721), (0x2728, 0x2728),
    (0x2733, 0x2734), (0x2744, 0x2744), (0x2747, 0x2747), (0x274C, 0x274C), (0x274E, 0x274E), (0x2753, 0x2755),
    (0x2757, 0x2757), (0x2763, 0x2764), (0x2795, 0x2797), (0x27A1, 0x27A1), (0x27B0, 0x27B0), (0x27BF, 0x27BF),
    (0x2934, 0x2935), (0x2B05, 0x2B07), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x3030, 0x3030),
    (0x303D, 0x303D), (0x3297, 0x3297), (0x3299, 0x3299), (0x1F004, 0x1F004), (0x1F02C, 0x1F02F),
    (0x1F094, 0x1F09F), (0x1F0AF, 0x1F0B0), (0x1F0C0, 0x1F0C0), (0x1F0CF, 0x1F0D0), (0x1F0F6, 0x1F0FF),
    (0x1F170, 0x1F171), (0x1F17E, 0x1F17F), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A), (0x1F1AE, 0x1F1E5),
    (0x1F201, 0x1F20F), (0x1F21A, 0x1F21A), (0x1F22F, 0x1F22F), (0x1F232, 0x1F23A), (0x1F23C, 0x1F23F),
    (0x1F249, 0x1F25F), (0x1F266, 0x1F321), (0x1F324, 0x1F393), (0x1F396, 0x1F397), (0x1F399, 0x1F39B),
    (0x1F39E, 0x1F3F0), (0x1F3F3, 0x1F3F5), (0x1F3F7, 0x1F3FA), (0x1F400, 0x1F4FD), (0x1F4FF, 0x1F53D),
    (0x1F549, 0x1F54E), (0x1F550, 0x1F567), (0x1F56F, 0x1F570), (0x1F573, 0x1F57A), (0x1F587, 0x1F587),
    (0x1F58A, 0x1F58D), (0x1F590, 0x1F590), (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A5), (0x1F5A8, 0x1F5A8),
    (0x1F5B1, 0x1F5B2), (0x1F5BC, 0x1F5BC), (0x1F5C2, 0x1F5C4), (0x1F5D1, 0x1F5D3), (0x1F5DC, 0x1F5DE),
    (0x1F5E1, 0x1F5E1), (0x1F5E3, 0x1F5E3), (0x1F5E8, 0x1F5E8), (0x1F5EF, 0x1F5EF), (0x1F5F3, 0x1F5F3),
    (0x1F5FA, 0x1F64F), (0x1F680, 0x1F6C5), (0x1F6CB, 0x1F6D2), (0x1F6D5, 0x1F6E5), (0x1F6E9, 0x1F6E9),
    (0x1F6EB, 0x1F6F0), (0x1F6F3, 0x1F6FF), (0x1F7DA, 0x1F7FF), (0x1F80C, 0x1F80F), (0x1F848, 0x1F84F),
    (0x1F85A, 0x1F85F), (0x1F888, 0x1F88F), (0x1F8AE, 0x1F8AF), (0x1F8BC, 0x1F8BF), (0x1F8C2, 0x1F8CF),
    (0x1F8D9, 0x1F8FF), (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA58, 0x1FA5F),
    (0x1FA6E, 0x1FAFF), (0x1FC00, 0x1FFFD),
];

const CAT_LT: &[(u32, u32)] = &[
    (0x01C5, 0x01C5), (0x01C8, 0x01C8), (0x01CB, 0x01CB), (0x01F2, 0x01F2), (0x1F88, 0x1F8F), (0x1F98, 0x1F9F),
    (0x1FA8, 0x1FAF), (0x1FBC, 0x1FBC), (0x1FCC, 0x1FCC), (0x1FFC, 0x1FFC),
];
const CAT_LM: &[(u32, u32)] = &[
    (0x02B0, 0x02C1), (0x02C6, 0x02D1), (0x02E0, 0x02E4), (0x02EC, 0x02EC), (0x02EE, 0x02EE), (0x0374, 0x0374),
    (0x037A, 0x037A), (0x0559, 0x0559), (0x0640, 0x0640), (0x06E5, 0x06E6), (0x07F4, 0x07F5), (0x07FA, 0x07FA),
    (0x081A, 0x081A), (0x0824, 0x0824), (0x0828, 0x0828), (0x08C9, 0x08C9), (0x0971, 0x0971), (0x0E46, 0x0E46),
    (0x0EC6, 0x0EC6), (0x10FC, 0x10FC), (0x17D7, 0x17D7), (0x1843, 0x1843), (0x1AA7, 0x1AA7), (0x1C78, 0x1C7D),
    (0x1D2C, 0x1D6A), (0x1D78, 0x1D78), (0x1D9B, 0x1DBF), (0x2071, 0x2071), (0x207F, 0x207F), (0x2090, 0x209C),
    (0x2C7C, 0x2C7D), (0x2D6F, 0x2D6F), (0x2E2F, 0x2E2F), (0x3005, 0x3005), (0x3031, 0x3035), (0x303B, 0x303B),
    (0x309D, 0x309E), (0x30FC, 0x30FE), (0xA015, 0xA015), (0xA4F8, 0xA4FD), (0xA60C, 0xA60C), (0xA67F, 0xA67F),
    (0xA69C, 0xA69D), (0xA717, 0xA71F), (0xA770, 0xA770), (0xA788, 0xA788), (0xA7F2, 0xA7F4), (0xA7F8, 0xA7F9),
    (0xA9CF, 0xA9CF), (0xA9E6, 0xA9E6), (0xAA70, 0xAA70), (0xAADD, 0xAADD), (0xAAF3, 0xAAF4), (0xAB5C, 0xAB5F),
    (0xAB69, 0xAB69), (0xFF70, 0xFF70), (0xFF9E, 0xFF9F), (0x10780, 0x10785), (0x10787, 0x107B0), (0x107B2, 0x107BA),
    (0x16B40, 0x16B43), (0x16F93, 0x16F9F), (0x16FE0, 0x16FE1), (0x16FE3, 0x16FE3), (0x1AFF0, 0x1AFF3), (0x1AFF5, 0x1AFFB),
    (0x1AFFD, 0x1AFFE), (0x1E030, 0x1E06D), (0x1E137, 0x1E13D), (0x1E4EB, 0x1E4EB), (0x1E94B, 0x1E94B),
];
const CAT_ND: &[(u32, u32)] = &[
    (0x0030, 0x0039), (0x0660, 0x0669), (0x06F0, 0x06F9), (0x07C0, 0x07C9), (0x0966, 0x096F), (0x09E6, 0x09EF),
    (0x0A66, 0x0A6F), (0x0AE6, 0x0AEF), (0x0B66, 0x0B6F), (0x0BE6, 0x0BEF), (0x0C66, 0x0C6F), (0x0CE6, 0x0CEF),
    (0x0D66, 0x0D6F), (0x0DE6, 0x0DEF), (0x0E50, 0x0E59), (0x0ED0, 0x0ED9), (0x0F20, 0x0F29), (0x1040, 0x1049),
    (0x1090, 0x1099), (0x17E0, 0x17E9), (0x1810, 0x1819), (0x1946, 0x194F), (0x19D0, 0x19D9), (0x1A80, 0x1A89),
    (0x1A90, 0x1A99), (0x1B50, 0x1B59), (0x1BB0, 0x1BB9), (0x1C40, 0x1C49), (0x1C50, 0x1C59), (0xA620, 0xA629),
    (0xA8D0, 0xA8D9), (0xA900, 0xA909), (0xA9D0, 0xA9D9), (0xA9F0, 0xA9F9), (0xAA50, 0xAA59), (0xABF0, 0xABF9),
    (0xFF10, 0xFF19), (0x104A0, 0x104A9), (0x10D30, 0x10D39), (0x11066, 0x1106F), (0x110F0, 0x110F9), (0x11136, 0x1113F),
    (0x111D0, 0x111D9), (0x112F0, 0x112F9), (0x11450, 0x11459), (0x114D0, 0x114D9), (0x11650, 0x11659), (0x116C0, 0x116C9),
    (0x11730, 0x11739), (0x118E0, 0x118E9), (0x11950, 0x11959), (0x11C50, 0x11C59), (0x11D50, 0x11D59), (0x11DA0, 0x11DA9),
    (0x11F50, 0x11F59), (0x16A60, 0x16A69), (0x16AC0, 0x16AC9), (0x16B50, 0x16B59), (0x1D7CE, 0x1D7FF), (0x1E140, 0x1E149),
    (0x1E2F0, 0x1E2F9), (0x1E4F0, 0x1E4F9), (0x1E950, 0x1E959), (0x1FBF0, 0x1FBF9),
];
const CAT_Z: &[(u32, u32)] = &[
    (0x0020, 0x0020), (0x00A0, 0x00A0), (0x1680, 0x1680), (0x2000, 0x200A), (0x2028, 0x2029), (0x202F, 0x202F),
    (0x205F, 0x205F), (0x3000, 0x3000),
];
const CAT_CF: &[(u32, u32)] = &[
    (0x00AD, 0x00AD), (0x0600, 0x0605), (0x061C, 0x061C), (0x06DD, 0x06DD), (0x070F, 0x070F), (0x0890, 0x0891),
    (0x08E2, 0x08E2), (0x180E, 0x180E), (0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x2064), (0x2066, 0x206F),
    (0xFEFF, 0xFEFF), (0xFFF9, 0xFFFB), (0x110BD, 0x110BD), (0x110CD, 0x110CD), (0x13430, 0x1343F), (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A), (0xE0001, 0xE0001), (0xE0020, 0xE007F),
];
const CAT_P: &[(u32, u32)] = &[
    (0x0021, 0x0023), (0x0025, 0x002A), (0x002C, 0x002F), (0x003A, 0x003B), (0x003F, 0x0040), (0x005B, 0x005D),
    (0x005F, 0x005F), (0x007B, 0x007B), (0x007D, 0x007D), (0x00A1, 0x00A1), (0x00A7, 0x00A7), (0x00AB, 0x00AB),
    (0x00B6, 0x00B7), (0x00BB, 0x00BB), (0x00BF, 0x00BF), (0x037E, 0x037E), (0x0387, 0x0387), (0x055A, 0x055F),
    (0x0589, 0x058A), (0x05BE, 0x05BE), (0x05C0, 0x05C0), (0x05C3, 0x05C3), (0x05C6, 0x05C6), (0x05F3, 0x05F4),
    (0x0609, 0x060A), (0x060C, 0x060D), (0x061B, 0x061B), (0x061D, 0x061F), (0x066A, 0x066D), (0x06D4, 0x06D4),
    (0x0700, 0x070D), (0x07F7, 0x07F9), (0x0830, 0x083E), (0x085E, 0x085E), (0x0964, 0x0965), (0x0970, 0x0970),
    (0x09FD, 0x09FD), (0x0A76, 0x0A76), (0x0AF0, 0x0AF0), (0x0C77, 0x0C77), (0x0C84, 0x0C84), (0x0DF4, 0x0DF4),
    (0x0E4F, 0x0E4F), (0x0E5A, 0x0E5B), (0x0F04, 0x0F12), (0x0F14, 0x0F14), (0x0F3A, 0x0F3D), (0x0F85, 0x0F85),
    (0x0FD0, 0x0FD4), (0x0FD9, 0x0FDA), (0x104A, 0x104F), (0x10FB, 0x10FB), (0x1360, 0x1368), (0x1400, 0x1400),
    (0x166E, 0x166E), (0x169B, 0x169C), (0x16EB, 0x16ED), (0x1735, 0x1736), (0x17D4, 0x17D6), (0x17D8, 0x17DA),
    (0x1800, 0x180A), (0x1944, 0x1945), (0x1A1E, 0x1A1F), (0x1AA0, 0x1AA6), (0x1AA8, 0x1AAD), (0x1B5A, 0x1B60),
    (0x1B7D, 0x1B7E), (0x1BFC, 0x1BFF), (0x1C3B, 0x1C3F), (0x1C7E, 0x1C7F), (0x1CC0, 0x1CC7), (0x1CD3, 0x1CD3),
    (0x2010, 0x2027), (0x2030, 0x2043), (0x2045, 0x2051), (0x2053, 0x205E), (0x207D, 0x207E), (0x208D, 0x208E),
    (0x2308, 0x230B), (0x2329, 0x232A), (0x2768, 0x2775), (0x27C5, 0x27C6), (0x27E6, 0x27EF), (0x2983, 0x2998),
    (0x29D8, 0x29DB), (0x29FC, 0x29FD), (0x2CF9, 0x2CFC), (0x2CFE, 0x2CFF), (0x2D70, 0x2D70), (0x2E00, 0x2E2E),
    (0x2E30, 0x2E4F), (0x2E52, 0x2E5D), (0x3001, 0x3003), (0x3008, 0x3011), (0x3014, 0x301F), (0x3030, 0x3030),
    (0x303D, 0x303D), (0x30A0, 0x30A0), (0x30FB, 0x30FB), (0xA4FE, 0xA4FF), (0xA60D, 0xA60F), (0xA673, 0xA673),
    (0xA67E, 0xA67E), (0xA6F2, 0xA6F7), (0xA874, 0xA877), (0xA8CE, 0xA8CF), (0xA8F8, 0xA8FA), (0xA8FC, 0xA8FC),
    (0xA92E, 0xA92F), (0xA95F, 0xA95F), (0xA9C1, 0xA9CD), (0xA9DE, 0xA9DF), (0xAA5C, 0xAA5F), (0xAADE, 0xAADF),
    (0xAAF0, 0xAAF1), (0xABEB, 0xABEB), (0xFD3E, 0xFD3F), (0xFE10, 0xFE19), (0xFE30, 0xFE52), (0xFE54, 0xFE61),
    (0xFE63, 0xFE63), (0xFE68, 0xFE68), (0xFE6A, 0xFE6B), (0xFF01, 0xFF03), (0xFF05, 0xFF0A), (0xFF0C, 0xFF0F),
    (0xFF1A, 0xFF1B), (0xFF1F, 0xFF20), (0xFF3B, 0xFF3D), (0xFF3F, 0xFF3F), (0xFF5B, 0xFF5B), (0xFF5D, 0xFF5D),
    (0xFF5F, 0xFF65), (0x10100, 0x10102), (0x1039F, 0x1039F), (0x103D0, 0x103D0), (0x1056F, 0x1056F), (0x10857, 0x10857),
    (0x1091F, 0x1091F), (0x1093F, 0x1093F), (0x10A50, 0x10A58), (0x10A7F, 0x10A7F), (0x10AF0, 0x10AF6), (0x10B39, 0x10B3F),
    (0x10B99, 0x10B9C), (0x10EAD, 0x10EAD), (0x10F55, 0x10F59), (0x10F86, 0x10F89), (0x11047, 0x1104D), (0x110BB, 0x110BC),
    (0x110BE, 0x110C1), (0x11140, 0x11143), (0x11174, 0x11175), (0x111C5, 0x111C8), (0x111CD, 0x111CD), (0x111DB, 0x111DB),
    (0x111DD, 0x111DF), (0x11238, 0x1123D), (0x112A9, 0x112A9), (0x1144B, 0x1144F), (0x1145A, 0x1145B), (0x1145D, 0x1145D),
    (0x114C6, 0x114C6), (0x115C1, 0x115D7), (0x11641, 0x11643), (0x11660, 0x1166C), (0x116B9, 0x116B9), (0x1173C, 0x1173E),
    (0x1183B, 0x1183B), (0x11944, 0x11946), (0x119E2, 0x119E2), (0x11A3F, 0x11A46), (0x11A9A, 0x11A9C), (0x11A9E, 0x11AA2),
    (0x11B00, 0x11B09), (0x11C41, 0x11C45), (0x11C70, 0x11C71), (0x11EF7, 0x11EF8), (0x11F43, 0x11F4F), (0x11FFF, 0x11FFF),
    (0x12470, 0x12474), (0x12FF1, 0x12FF2), (0x16A6E, 0x16A6F), (0x16AF5, 0x16AF5), (0x16B37, 0x16B3B), (0x16B44, 0x16B44),
    (0x16E97, 0x16E9A), (0x16FE2, 0x16FE2), (0x1BC9F, 0x1BC9F), (0x1DA87, 0x1DA8B), (0x1E95E, 0x1E95F),
];
const CAT_S: &[(u32, u32)] = &[
    (0x0024, 0x0024), (0x002B, 0x002B), (0x003C, 0x003E), (0x005E, 0x005E), (0x0060, 0x0060), (0x007C, 0x007C),
    (0x007E, 0x007E), (0x00A2, 0x00A6), (0x00A8, 0x00A9), (0x00AC, 0x00AC), (0x00AE, 0x00B1), (0x00B4, 0x00B4),
    (0x00B8, 0x00B8), (0x00D7, 0x00D7), (0x00F7, 0x00F7), (0x02C2, 0x02C5), (0x02D2, 0x02DF), (0x02E5, 0x02EB),
    (0x02ED, 0x02ED), (0x02EF, 0x02FF), (0x0375, 0x0375), (0x0384, 0x0385), (0x03F6, 0x03F6), (0x0482, 0x0482),
    (0x058D, 0x058F), (0x0606, 0x0608), (0x060B, 0x060B), (0x060E, 0x060F), (0x06DE, 0x06DE), (0x06E9, 0x06E9),
    (0x06FD, 0x06FE), (0x07F6, 0x07F6), (0x07FE, 0x07FF), (0x0888, 0x0888), (0x09F2, 0x09F3), (0x09FA, 0x09FB),
    (0x0AF1, 0x0AF1), (0x0B70, 0x0B70), (0x0BF3, 0x0BFA), (0x0C7F, 0x0C7F), (0x0D4F, 0x0D4F), (0x0D79, 0x0D79),
    (0x0E3F, 0x0E3F), (0x0F01, 0x0F03), (0x0F13, 0x0F13), (0x0F15, 0x0F17), (0x0F1A, 0x0F1F), (0x0F34, 0x0F34),
    (0x0F36, 0x0F36), (0x0F38, 0x0F38), (0x0FBE, 0x0FC5), (0x0FC7, 0x0FCC), (0x0FCE, 0x0FCF), (0x0FD5, 0x0FD8),
    (0x109E, 0x109F), (0x1390, 0x1399), (0x166D, 0x166D), (0x17DB, 0x17DB), (0x1940, 0x1940), (0x19DE, 0x19FF),
    (0x1B61, 0x1B6A), (0x1B74, 0x1B7C), (0x1FBD, 0x1FBD), (0x1FBF, 0x1FC1), (0x1FCD, 0x1FCF), (0x1FDD, 0x1FDF),
    (0x1FED, 0x1FEF), (0x1FFD, 0x1FFE), (0x2044, 0x2044), (0x2052, 0x2052), (0x207A, 0x207C), (0x208A, 0x208C),
    (0x20A0, 0x20C0), (0x2100, 0x2101), (0x2103, 0x2106), (0x2108, 0x2109), (0x2114, 0x2114), (0x2116, 0x2118),
    (0x211E, 0x2123), (0x2125, 0x2125), (0x2127, 0x2127), (0x2129, 0x2129), (0x212E, 0x212E), (0x213A, 0x213B),
    (0x2140, 0x2144), (0x214A, 0x214D), (0x214F, 0x214F), (0x218A, 0x218B), (0x2190, 0x2307), (0x230C, 0x2328),
    (0x232B, 0x2426), (0x2440, 0x244A), (0x249C, 0x24E9), (0x2500, 0x2767), (0x2794, 0x27C4), (0x27C7, 0x27E5),
    (0x27F0, 0x2982), (0x2999, 0x29D7), (0x29DC, 0x29FB), (0x29FE, 0x2B73), (0x2B76, 0x2B95), (0x2B97, 0x2BFF),
    (0x2CE5, 0x2CEA), (0x2E50, 0x2E51), (0x2E80, 0x2E99), (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5), (0x2FF0, 0x2FFB),
    (0x3004, 0x3004), (0x3012, 0x3013), (0x3020, 0x3020), (0x3036, 0x3037), (0x303E, 0x303F), (0x309B, 0x309C),
    (0x3190, 0x3191), (0x3196, 0x319F), (0x31C0, 0x31E3), (0x3200, 0x321E), (0x322A, 0x3247), (0x3250, 0x3250),
    (0x3260, 0x327F), (0x328A, 0x32B0), (0x32C0, 0x33FF), (0x4DC0, 0x4DFF), (0xA490, 0xA4C6), (0xA700, 0xA716),
    (0xA720, 0xA721), (0xA789, 0xA78A), (0xA828, 0xA82B), (0xA836, 0xA839), (0xAA77, 0xAA79), (0xAB5B, 0xAB5B),
    (0xAB6A, 0xAB6B), (0xFB29, 0xFB29), (0xFBB2, 0xFBC2), (0xFD40, 0xFD4F), (0xFDCF, 0xFDCF), (0xFDFC, 0xFDFF),
    (0xFE62, 0xFE62), (0xFE64, 0xFE66), (0xFE69, 0xFE69), (0xFF04, 0xFF04), (0xFF0B, 0xFF0B), (0xFF1C, 0xFF1E),
    (0xFF3E, 0xFF3E), (0xFF40, 0xFF40), (0xFF5C, 0xFF5C), (0xFF5E, 0xFF5E), (0xFFE0, 0xFFE6), (0xFFE8, 0xFFEE),
    (0xFFFC, 0xFFFD), (0x10137, 0x1013F), (0x10179, 0x10189), (0x1018C, 0x1018E), (0x10190, 0x1019C), (0x101A0, 0x101A0),
    (0x101D0, 0x101FC), (0x10877, 0x10878), (0x10AC8, 0x10AC8), (0x1173F, 0x1173F), (0x11FD5, 0x11FF1), (0x16B3C, 0x16B3F),
    (0x16B45, 0x16B45), (0x1BC9C, 0x1BC9C), (0x1CF50, 0x1CFC3), (0x1D000, 0x1D0F5), (0x1D100, 0x1D126), (0x1D129, 0x1D164),
    (0x1D16A, 0x1D16C), (0x1D183, 0x1D184), (0x1D18C, 0x1D1A9), (0x1D1AE, 0x1D1EA), (0x1D200, 0x1D241), (0x1D245, 0x1D245),
    (0x1D300, 0x1D356), (0x1D6C1, 0x1D6C1), (0x1D6DB, 0x1D6DB), (0x1D6FB, 0x1D6FB), (0x1D715, 0x1D715), (0x1D735, 0x1D735),
    (0x1D74F, 0x1D74F), (0x1D76F, 0x1D76F), (0x1D789, 0x1D789), (0x1D7A9, 0x1D7A9), (0x1D7C3, 0x1D7C3), (0x1D800, 0x1D9FF),
    (0x1DA37, 0x1DA3A), (0x1DA6D, 0x1DA74), (0x1DA76, 0x1DA83), (0x1DA85, 0x1DA86), (0x1E14F, 0x1E14F), (0x1E2FF, 0x1E2FF),
    (0x1ECAC, 0x1ECAC), (0x1ECB0, 0x1ECB0), (0x1ED2E, 0x1ED2E), (0x1EEF0, 0x1EEF1), (0x1F000, 0x1F02B), (0x1F030, 0x1F093),
    (0x1F0A0, 0x1F0AE), (0x1F0B1, 0x1F0BF), (0x1F0C1, 0x1F0CF), (0x1F0D1, 0x1F0F5), (0x1F10D, 0x1F1AD), (0x1F1E6, 0x1F202),
    (0x1F210, 0x1F23B), (0x1F240, 0x1F248), (0x1F250, 0x1F251), (0x1F260, 0x1F265), (0x1F300, 0x1F6D7), (0x1F6DC, 0x1F6EC),
    (0x1F6F0, 0x1F6FC), (0x1F700, 0x1F776), (0x1F77B, 0x1F7D9), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F800, 0x1F80B),
    (0x1F810, 0x1F847), (0x1F850, 0x1F859), (0x1F860, 0x1F887), (0x1F890, 0x1F8AD), (0x1F8B0, 0x1F8B1), (0x1F900, 0x1FA53),
    (0x1FA60, 0x1FA6D), (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA88), (0x1FA90, 0x1FABD), (0x1FABF, 0x1FAC5), (0x1FACE, 0x1FADB),
    (0x1FAE0, 0x1FAE8), (0x1FAF0, 0x1FAF8), (0x1FB00, 0x1FB92), (0x1FB94, 0x1FBCA),
];
const CAT_M: &[(u32, u32)] = &[
    (0x0300, 0x036F), (0x0483, 0x0489), (0x0591, 0x05BD), (0x05BF, 0x05BF), (0x05C1, 0x05C2), (0x05C4, 0x05C5),
    (0x05C7, 0x05C7), (0x0610, 0x061A), (0x064B, 0x065F), (0x0670, 0x0670), (0x06D6, 0x06DC), (0x06DF, 0x06E4),
    (0x06E7, 0x06E8), (0x06EA, 0x06ED), (0x0711, 0x0711), (0x0730, 0x074A), (0x07A6, 0x07B0), (0x07EB, 0x07F3),
    (0x07FD, 0x07FD), (0x0816, 0x0819), (0x081B, 0x0823), (0x0825, 0x0827), (0x0829, 0x082D), (0x0859, 0x085B),
    (0x0898, 0x089F), (0x08CA, 0x08E1), (0x08E3, 0x0903), (0x093A, 0x093C), (0x093E, 0x094F), (0x0951, 0x0957),
    (0x0962, 0x0963), (0x0981, 0x0983), (0x09BC, 0x09BC), (0x09BE, 0x09C4), (0x09C7, 0x09C8), (0x09CB, 0x09CD),
    (0x09D7, 0x09D7), (0x09E2, 0x09E3), (0x09FE, 0x09FE), (0x0A01, 0x0A03), (0x0A3C, 0x0A3C), (0x0A3E, 0x0A42),
    (0x0A47, 0x0A48), (0x0A4B, 0x0A4D), (0x0A51, 0x0A51), (0x0A70, 0x0A71), (0x0A75, 0x0A75), (0x0A81, 0x0A83),
    (0x0ABC, 0x0ABC), (0x0ABE, 0x0AC5), (0x0AC7, 0x0AC9), (0x0ACB, 0x0ACD), (0x0AE2, 0x0AE3), (0x0AFA, 0x0AFF),
    (0x0B01, 0x0B03), (0x0B3C, 0x0B3C), (0x0B3E, 0x0B44), (0x0B47, 0x0B48), (0x0B4B, 0x0B4D), (0x0B55, 0x0B57),
    (0x0B62, 0x0B63), (0x0B82, 0x0B82), (0x0BBE, 0x0BC2), (0x0BC6, 0x0BC8), (0x0BCA, 0x0BCD), (0x0BD7, 0x0BD7),
    (0x0C00, 0x0C04), (0x0C3C, 0x0C3C), (0x0C3E, 0x0C44), (0x0C46, 0x0C48), (0x0C4A, 0x0C4D), (0x0C55, 0x0C56),
    (0x0C62, 0x0C63), (0x0C81, 0x0C83), (0x0CBC, 0x0CBC), (0x0CBE, 0x0CC4), (0x0CC6, 0x0CC8), (0x0CCA, 0x0CCD),
    (0x0CD5, 0x0CD6), (0x0CE2, 0x0CE3), (0x0CF3, 0x0CF3), (0x0D00, 0x0D03), (0x0D3B, 0x0D3C), (0x0D3E, 0x0D44),
    (0x0D46, 0x0D48), (0x0D4A, 0x0D4D), (0x0D57, 0x0D57), (0x0D62, 0x0D63), (0x0D81, 0x0D83), (0x0DCA, 0x0DCA),
    (0x0DCF, 0x0DD4), (0x0DD6, 0x0DD6), (0x0DD8, 0x0DDF), (0x0DF2, 0x0DF3), (0x0E31, 0x0E31), (0x0E34, 0x0E3A),
    (0x0E47, 0x0E4E), (0x0EB1, 0x0EB1), (0x0EB4, 0x0EBC), (0x0EC8, 0x0ECE), (0x0F18, 0x0F19), (0x0F35, 0x0F35),
    (0x0F37, 0x0F37), (0x0F39, 0x0F39), (0x0F3E, 0x0F3F), (0x0F71, 0x0F84), (0x0F86, 0x0F87), (0x0F8D, 0x0F97),
    (0x0F99, 0x0FBC), (0x0FC6, 0x0FC6), (0x102B, 0x103E), (0x1056, 0x1059), (0x105E, 0x1060), (0x1062, 0x1064),
    (0x1067, 0x106D), (0x1071, 0x1074), (0x1082, 0x108D), (0x108F, 0x108F), (0x109A, 0x109D), (0x135D, 0x135F),
    (0x1712, 0x1715), (0x1732, 0x1734), (0x1752, 0x1753), (0x1772, 0x1773), (0x17B4, 0x17D3), (0x17DD, 0x17DD),
    (0x180B, 0x180D), (0x180F, 0x180F), (0x1885, 0x1886), (0x18A9, 0x18A9), (0x1920, 0x192B), (0x1930, 0x193B),
    (0x1A17, 0x1A1B), (0x1A55, 0x1A5E), (0x1A60, 0x1A7C), (0x1A7F, 0x1A7F), (0x1AB0, 0x1ACE), (0x1B00, 0x1B04),
    (0x1B34, 0x1B44), (0x1B6B, 0x1B73), (0x1B80, 0x1B82), (0x1BA1, 0x1BAD), (0x1BE6, 0x1BF3), (0x1C24, 0x1C37),
    (0x1CD0, 0x1CD2), (0x1CD4, 0x1CE8), (0x1CED, 0x1CED), (0x1CF4, 0x1CF4), (0x1CF7, 0x1CF9), (0x1DC0, 0x1DFF),
    (0x20D0, 0x20F0), (0x2CEF, 0x2CF1), (0x2D7F, 0x2D7F), (0x2DE0, 0x2DFF), (0x302A, 0x302F), (0x3099, 0x309A),
    (0xA66F, 0xA672), (0xA674, 0xA67D), (0xA69E, 0xA69F), (0xA6F0, 0xA6F1), (0xA802, 0xA802), (0xA806, 0xA806),
    (0xA80B, 0xA80B), (0xA823, 0xA827), (0xA82C, 0xA82C), (0xA880, 0xA881), (0xA8B4, 0xA8C5), (0xA8E0, 0xA8F1),
    (0xA8FF, 0xA8FF), (0xA926, 0xA92D), (0xA947, 0xA953), (0xA980, 0xA983), (0xA9B3, 0xA9C0), (0xA9E5, 0xA9E5),
    (0xAA29, 0xAA36), (0xAA43, 0xAA43), (0xAA4C, 0xAA4D), (0xAA7B, 0xAA7D), (0xAAB0, 0xAAB0), (0xAAB2, 0xAAB4),
    (0xAAB7, 0xAAB8), (0xAABE, 0xAABF), (0xAAC1, 0xAAC1), (0xAAEB, 0xAAEF), (0xAAF5, 0xAAF6), (0xABE3, 0xABEA),
    (0xABEC, 0xABED), (0xFB1E, 0xFB1E), (0xFE00, 0xFE0F), (0xFE20, 0xFE2F), (0x101FD, 0x101FD), (0x102E0, 0x102E0),
    (0x10376, 0x1037A), (0x10A01, 0x10A03), (0x10A05, 0x10A06), (0x10A0C, 0x10A0F), (0x10A38, 0x10A3A), (0x10A3F, 0x10A3F),
    (0x10AE5, 0x10AE6), (0x10D24, 0x10D27), (0x10EAB, 0x10EAC), (0x10EFD, 0x10EFF), (0x10F46, 0x10F50), (0x10F82, 0x10F85),
    (0x11000, 0x11002), (0x11038, 0x11046), (0x11070, 0x11070), (0x11073, 0x11074), (0x1107F, 0x11082), (0x110B0, 0x110BA),
    (0x110C2, 0x110C2), (0x11100, 0x11102), (0x11127, 0x11134), (0x11145, 0x11146), (0x11173, 0x11173), (0x11180, 0x11182),
    (0x111B3, 0x111C0), (0x111C9, 0x111CC), (0x111CE, 0x111CF), (0x1122C, 0x11237), (0x1123E, 0x1123E), (0x11241, 0x11241),
    (0x112DF, 0x112EA), (0x11300, 0x11303), (0x1133B, 0x1133C), (0x1133E, 0x11344), (0x11347, 0x11348), (0x1134B, 0x1134D),
    (0x11357, 0x11357), (0x11362, 0x11363), (0x11366, 0x1136C), (0x11370, 0x11374), (0x11435, 0x11446), (0x1145E, 0x1145E),
    (0x114B0, 0x114C3), (0x115AF, 0x115B5), (0x115B8, 0x115C0), (0x115DC, 0x115DD), (0x11630, 0x11640), (0x116AB, 0x116B7),
    (0x1171D, 0x1172B), (0x1182C, 0x1183A), (0x11930, 0x11935), (0x11937, 0x11938), (0x1193B, 0x1193E), (0x11940, 0x11940),
    (0x11942, 0x11943), (0x119D1, 0x119D7), (0x119DA, 0x119E0), (0x119E4, 0x119E4), (0x11A01, 0x11A0A), (0x11A33, 0x11A39),
    (0x11A3B, 0x11A3E), (0x11A47, 0x11A47), (0x11A51, 0x11A5B), (0x11A8A, 0x11A99), (0x11C2F, 0x11C36), (0x11C38, 0x11C3F),
    (0x11C92, 0x11CA7), (0x11CA9, 0x11CB6), (0x11D31, 0x11D36), (0x11D3A, 0x11D3A), (0x11D3C, 0x11D3D), (0x11D3F, 0x11D45),
    (0x11D47, 0x11D47), (0x11D8A, 0x11D8E), (0x11D90, 0x11D91), (0x11D93, 0x11D97), (0x11EF3, 0x11EF6), (0x11F00, 0x11F01),
    (0x11F03, 0x11F03), (0x11F34, 0x11F3A), (0x11F3E, 0x11F42), (0x13440, 0x13440), (0x13447, 0x13455), (0x16AF0, 0x16AF4),
    (0x16B30, 0x16B36), (0x16F4F, 0x16F4F), (0x16F51, 0x16F87), (0x16F8F, 0x16F92), (0x16FE4, 0x16FE4), (0x16FF0, 0x16FF1),
    (0x1BC9D, 0x1BC9E), (0x1CF00, 0x1CF2D), (0x1CF30, 0x1CF46), (0x1D165, 0x1D169), (0x1D16D, 0x1D172), (0x1D17B, 0x1D182),
    (0x1D185, 0x1D18B), (0x1D1AA, 0x1D1AD), (0x1D242, 0x1D244), (0x1DA00, 0x1DA36), (0x1DA3B, 0x1DA6C), (0x1DA75, 0x1DA75),
    (0x1DA84, 0x1DA84), (0x1DA9B, 0x1DA9F), (0x1DAA1, 0x1DAAF), (0x1E000, 0x1E006), (0x1E008, 0x1E018), (0x1E01B, 0x1E021),
    (0x1E023, 0x1E024), (0x1E026, 0x1E02A), (0x1E08F, 0x1E08F), (0x1E130, 0x1E136), (0x1E2AE, 0x1E2AE), (0x1E2EC, 0x1E2EF),
    (0x1E4EC, 0x1E4EF), (0x1E8D0, 0x1E8D6), (0x1E944, 0x1E94A), (0xE0100, 0xE01EF),
];
const EMOJI_RANGES: &[(u32, u32)] = &[
    (0x0023, 0x0023), (0x002A, 0x002A), (0x0030, 0x0039), (0x00A9, 0x00A9), (0x00AE, 0x00AE), (0x203C, 0x203C),
    (0x2049, 0x2049), (0x2122, 0x2122), (0x2139, 0x2139), (0x2194, 0x2199), (0x21A9, 0x21AA), (0x231A, 0x231B),
    (0x2328, 0x2328), (0x23CF, 0x23CF), (0x23E9, 0x23F3), (0x23F8, 0x23FA), (0x24C2, 0x24C2), (0x25AA, 0x25AB),
    (0x25B6, 0x25B6), (0x25C0, 0x25C0), (0x25FB, 0x25FE), (0x2600, 0x2604), (0x260E, 0x260E), (0x2611, 0x2611),
    (0x2614, 0x2615), (0x2618, 0x2618), (0x261D, 0x261D), (0x2620, 0x2620), (0x2622, 0x2623), (0x2626, 0x2626),
    (0x262A, 0x262A), (0x262E, 0x262F), (0x2638, 0x263A), (0x2640, 0x2640), (0x2642, 0x2642), (0x2648, 0x2653),
    (0x265F, 0x2660), (0x2663, 0x2663), (0x2665, 0x2666), (0x2668, 0x2668), (0x267B, 0x267B), (0x267E, 0x267F),
    (0x2692, 0x2697), (0x2699, 0x2699), (0x269B, 0x269C), (0x26A0, 0x26A1), (0x26A7, 0x26A7), (0x26AA, 0x26AB),
    (0x26B0, 0x26B1), (0x26BD, 0x26BE), (0x26C4, 0x26C5), (0x26C8, 0x26C8), (0x26CE, 0x26CF), (0x26D1, 0x26D1),
    (0x26D3, 0x26D4), (0x26E9, 0x26EA), (0x26F0, 0x26F5), (0x26F7, 0x26FA), (0x26FD, 0x26FD), (0x2702, 0x2702),
    (0x2705, 0x2705), (0x2708, 0x270D), (0x270F, 0x270F), (0x2712, 0x2712), (0x2714, 0x2714), (0x2716, 0x2716),
    (0x271D, 0x271D), (0x2721, 0x2721), (0x2728, 0x2728), (0x2733, 0x2734), (0x2744, 0x2744), (0x2747, 0x2747),
    (0x274C, 0x274C), (0x274E, 0x274E), (0x2753, 0x2755), (0x2757, 0x2757), (0x2763, 0x2764), (0x2795, 0x2797),
    (0x27A1, 0x27A1), (0x27B0, 0x27B0), (0x27BF, 0x27BF), (0x2934, 0x2935), (0x2B05, 0x2B07), (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x3030, 0x3030), (0x303D, 0x303D), (0x3297, 0x3297), (0x3299, 0x3299),
    (0x1F004, 0x1F004), (0x1F0CF, 0x1F0CF), (0x1F170, 0x1F171), (0x1F17E, 0x1F17F), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A),
    (0x1F1E6, 0x1F1FF), (0x1F201, 0x1F202), (0x1F21A, 0x1F21A), (0x1F22F, 0x1F22F), (0x1F232, 0x1F23A), (0x1F250, 0x1F251),
    (0x1F300, 0x1F321), (0x1F324, 0x1F393), (0x1F396, 0x1F397), (0x1F399, 0x1F39B), (0x1F39E, 0x1F3F0), (0x1F3F3, 0x1F3F5),
    (0x1F3F7, 0x1F4FD), (0x1F4FF, 0x1F53D), (0x1F549, 0x1F54E), (0x1F550, 0x1F567), (0x1F56F, 0x1F570), (0x1F573, 0x1F57A),
    (0x1F587, 0x1F587), (0x1F58A, 0x1F58D), (0x1F590, 0x1F590), (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A5), (0x1F5A8, 0x1F5A8),
    (0x1F5B1, 0x1F5B2), (0x1F5BC, 0x1F5BC), (0x1F5C2, 0x1F5C4), (0x1F5D1, 0x1F5D3), (0x1F5DC, 0x1F5DE), (0x1F5E1, 0x1F5E1),
    (0x1F5E3, 0x1F5E3), (0x1F5E8, 0x1F5E8), (0x1F5EF, 0x1F5EF), (0x1F5F3, 0x1F5F3), (0x1F5FA, 0x1F64F), (0x1F680, 0x1F6C5),
    (0x1F6CB, 0x1F6D2), (0x1F6D5, 0x1F6D8), (0x1F6DC, 0x1F6E5), (0x1F6E9, 0x1F6E9), (0x1F6EB, 0x1F6EC), (0x1F6F0, 0x1F6F0),
    (0x1F6F3, 0x1F6FC), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF),
    (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA8A), (0x1FA8E, 0x1FAC6), (0x1FAC8, 0x1FAC8), (0x1FACD, 0x1FADC), (0x1FADF, 0x1FAEA),
    (0x1FAEF, 0x1FAF8),
];
const EMOJI_COMPONENT: &[(u32, u32)] = &[
    (0x0023, 0x0023), (0x002A, 0x002A), (0x0030, 0x0039), (0x200D, 0x200D), (0x20E3, 0x20E3), (0xFE0F, 0xFE0F),
    (0x1F1E6, 0x1F1FF), (0x1F3FB, 0x1F3FF), (0x1F9B0, 0x1F9B3), (0xE0020, 0xE007F),
];
const EMOJI_PRESENTATION: &[(u32, u32)] = &[
    (0x231A, 0x231B), (0x23E9, 0x23EC), (0x23F0, 0x23F0), (0x23F3, 0x23F3), (0x25FD, 0x25FE), (0x2614, 0x2615),
    (0x2648, 0x2653), (0x267F, 0x267F), (0x2693, 0x2693), (0x26A1, 0x26A1), (0x26AA, 0x26AB), (0x26BD, 0x26BE),
    (0x26C4, 0x26C5), (0x26CE, 0x26CE), (0x26D4, 0x26D4), (0x26EA, 0x26EA), (0x26F2, 0x26F3), (0x26F5, 0x26F5),
    (0x26FA, 0x26FA), (0x26FD, 0x26FD), (0x2705, 0x2705), (0x270A, 0x270B), (0x2728, 0x2728), (0x274C, 0x274C),
    (0x274E, 0x274E), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797), (0x27B0, 0x27B0), (0x27BF, 0x27BF),
    (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x1F004, 0x1F004), (0x1F0CF, 0x1F0CF), (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A), (0x1F1E6, 0x1F1FF), (0x1F201, 0x1F201), (0x1F21A, 0x1F21A), (0x1F22F, 0x1F22F), (0x1F232, 0x1F236),
    (0x1F238, 0x1F23A), (0x1F250, 0x1F251), (0x1F300, 0x1F320), (0x1F32D, 0x1F335), (0x1F337, 0x1F37C), (0x1F37E, 0x1F393),
    (0x1F3A0, 0x1F3CA), (0x1F3CF, 0x1F3D3), (0x1F3E0, 0x1F3F0), (0x1F3F4, 0x1F3F4), (0x1F3F8, 0x1F43E), (0x1F440, 0x1F440),
    (0x1F442, 0x1F4FC), (0x1F4FF, 0x1F53D), (0x1F54B, 0x1F54E), (0x1F550, 0x1F567), (0x1F57A, 0x1F57A), (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A4), (0x1F5FB, 0x1F64F), (0x1F680, 0x1F6C5), (0x1F6CC, 0x1F6CC), (0x1F6D0, 0x1F6D2), (0x1F6D5, 0x1F6D8),
    (0x1F6DC, 0x1F6DF), (0x1F6EB, 0x1F6EC), (0x1F6F4, 0x1F6FC), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA8A), (0x1FA8E, 0x1FAC6), (0x1FAC8, 0x1FAC8),
    (0x1FACD, 0x1FADC), (0x1FADF, 0x1FAEA), (0x1FAEF, 0x1FAF8),
];
const EMOJI_MODIFIER_BASE: &[(u32, u32)] = &[
    (0x261D, 0x261D), (0x26F9, 0x26F9), (0x270A, 0x270D), (0x1F385, 0x1F385), (0x1F3C2, 0x1F3C4), (0x1F3C7, 0x1F3C7),
    (0x1F3CA, 0x1F3CC), (0x1F442, 0x1F443), (0x1F446, 0x1F450), (0x1F466, 0x1F478), (0x1F47C, 0x1F47C), (0x1F481, 0x1F483),
    (0x1F485, 0x1F487), (0x1F48F, 0x1F48F), (0x1F491, 0x1F491), (0x1F4AA, 0x1F4AA), (0x1F574, 0x1F575), (0x1F57A, 0x1F57A),
    (0x1F590, 0x1F590), (0x1F595, 0x1F596), (0x1F645, 0x1F647), (0x1F64B, 0x1F64F), (0x1F6A3, 0x1F6A3), (0x1F6B4, 0x1F6B6),
    (0x1F6C0, 0x1F6C0), (0x1F6CC, 0x1F6CC), (0x1F90C, 0x1F90C), (0x1F90F, 0x1F90F), (0x1F918, 0x1F91F), (0x1F926, 0x1F926),
    (0x1F930, 0x1F939), (0x1F93C, 0x1F93E), (0x1F977, 0x1F977), (0x1F9B5, 0x1F9B6), (0x1F9B8, 0x1F9B9), (0x1F9BB, 0x1F9BB),
    (0x1F9CD, 0x1F9CF), (0x1F9D1, 0x1F9DD), (0x1FAC3, 0x1FAC5), (0x1FAF0, 0x1FAF8),
];
const SCRIPT_LATIN: &[(u32, u32)] = &[
    (0x0041, 0x005A), (0x0061, 0x007A), (0x00AA, 0x00AA), (0x00BA, 0x00BA), (0x00C0, 0x00D6), (0x00D8, 0x00F6),
    (0x00F8, 0x02B8), (0x02E0, 0x02E4), (0x1D00, 0x1D25), (0x1D2C, 0x1D5C), (0x1D62, 0x1D65), (0x1D6B, 0x1D77),
    (0x1D79, 0x1DBE), (0x1E00, 0x1EFF), (0x2071, 0x2071), (0x207F, 0x207F), (0x2090, 0x209C), (0x212A, 0x212B),
    (0x2132, 0x2132), (0x214E, 0x214E), (0x2160, 0x2188), (0x2C60, 0x2C7F), (0xA722, 0xA7FF), (0xAB30, 0xAB6B),
    (0xFB00, 0xFB06), (0xFF21, 0xFF3A), (0xFF41, 0xFF5A),
];
const SCRIPT_HAN: &[(u32, u32)] = &[
    (0x2E80, 0x2E99), (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5), (0x3005, 0x3005), (0x3007, 0x3007), (0x3021, 0x3029),
    (0x3038, 0x303B), (0x3400, 0x4DBF), (0x4E00, 0x9FFF), (0xF900, 0xFA6D), (0xFA70, 0xFAD9), (0x20000, 0x2A6DF),
    (0x2A700, 0x2B739), (0x2B740, 0x2B81D), (0x2B820, 0x2CEA1), (0x2CEB0, 0x2EBE0), (0x2F800, 0x2FA1D), (0x30000, 0x3134A),
    (0x31350, 0x323AF),
];
const SCRIPT_HIRAGANA: &[(u32, u32)] = &[
    (0x3041, 0x3096), (0x309D, 0x309F), (0x1B001, 0x1B11F), (0x1B132, 0x1B132), (0x1B150, 0x1B152),
];
const SCRIPT_KATAKANA: &[(u32, u32)] = &[
    (0x30A1, 0x30FA), (0x30FD, 0x30FF), (0x31F0, 0x31FF), (0x32D0, 0x32FE), (0x3300, 0x3357), (0xFF66, 0xFF6F),
    (0xFF71, 0xFF9D), (0x1B000, 0x1B000), (0x1B120, 0x1B122), (0x1B155, 0x1B155), (0x1B164, 0x1B167),
];
const SCRIPT_CYRILLIC: &[(u32, u32)] = &[
    (0x0400, 0x0484), (0x0487, 0x052F), (0x1C80, 0x1C88), (0x1D2B, 0x1D2B), (0x1D78, 0x1D78), (0x2DE0, 0x2DFF),
    (0xA640, 0xA69F), (0xFE2E, 0xFE2F),
];
const SCRIPT_GREEK: &[(u32, u32)] = &[
    (0x0370, 0x0373), (0x0375, 0x0377), (0x037A, 0x037D), (0x037F, 0x037F), (0x0384, 0x0384), (0x0386, 0x0386),
    (0x0388, 0x038A), (0x038C, 0x038C), (0x038E, 0x03A1), (0x03A3, 0x03E1), (0x03F0, 0x03FF), (0x1D26, 0x1D2A),
    (0x1D5D, 0x1D61), (0x1D66, 0x1D6A), (0x1DBF, 0x1DBF), (0x1F00, 0x1F15), (0x1F18, 0x1F1D), (0x1F20, 0x1F45),
    (0x1F48, 0x1F4D), (0x1F50, 0x1F57), (0x1F59, 0x1F59), (0x1F5B, 0x1F5B), (0x1F5D, 0x1F5D), (0x1F5F, 0x1F7D),
    (0x1F80, 0x1FB4), (0x1FB6, 0x1FC4), (0x1FC6, 0x1FD3), (0x1FD6, 0x1FDB), (0x1FDD, 0x1FEF), (0x1FF2, 0x1FF4),
    (0x1FF6, 0x1FFE), (0x2126, 0x2126), (0xAB65, 0xAB65),
];
const SCRIPT_ARABIC: &[(u32, u32)] = &[
    (0x0600, 0x0604), (0x0606, 0x060B), (0x060D, 0x061A), (0x061C, 0x061E), (0x0620, 0x063F), (0x0641, 0x064A),
    (0x0656, 0x066F), (0x0671, 0x06DC), (0x06DE, 0x06FF), (0x0750, 0x077F), (0x0870, 0x088E), (0x0890, 0x0891),
    (0x0898, 0x08E1), (0x08E3, 0x08FF), (0xFB50, 0xFBC2), (0xFBD3, 0xFD3D), (0xFD40, 0xFD8F), (0xFD92, 0xFDC7),
    (0xFDF0, 0xFDFF), (0xFE70, 0xFE74), (0xFE76, 0xFEFC),
];
const SCRIPT_HEBREW: &[(u32, u32)] = &[
    (0x0591, 0x05C7), (0x05D0, 0x05EA), (0x05EF, 0x05F4), (0xFB1D, 0xFB36), (0xFB38, 0xFB3C), (0xFB3E, 0xFB3E),
    (0xFB40, 0xFB41), (0xFB43, 0xFB44), (0xFB46, 0xFB4F),
];
const SCRIPT_HANGUL: &[(u32, u32)] = &[
    (0x1100, 0x11FF), (0x302E, 0x302F), (0x3131, 0x318E), (0x3200, 0x321E), (0x3260, 0x327E), (0xA960, 0xA97C),
    (0xAC00, 0xD7A3), (0xD7B0, 0xD7C6), (0xD7CB, 0xD7FB), (0xFFA0, 0xFFDC),
];
const SCRIPT_DEVANAGARI: &[(u32, u32)] = &[
    (0x0900, 0x0950), (0x0955, 0x0963), (0x0966, 0x097F), (0xA8E0, 0xA8FF),
];
const SCRIPT_THAI: &[(u32, u32)] = &[
    (0x0E01, 0x0E3A), (0x0E40, 0x0E5B),
];
const SCRIPT_COMMON: &[(u32, u32)] = &[
    (0x0000, 0x0040), (0x005B, 0x0060), (0x007B, 0x00A9), (0x00AB, 0x00B9), (0x00BB, 0x00BF), (0x00D7, 0x00D7),
    (0x00F7, 0x00F7), (0x02B9, 0x02DF), (0x02E5, 0x02FF), (0x2000, 0x200B), (0x200E, 0x206F), (0x20A0, 0x20CF),
    (0x2100, 0x2125), (0x2127, 0x2129), (0x212C, 0x2131), (0x2133, 0x214D), (0x214F, 0x215F), (0x2189, 0x27FF),
    (0x2900, 0x2BFF), (0x3000, 0x3004), (0x3006, 0x3006), (0x3008, 0x3020), (0x3030, 0x3037), (0x303C, 0x303F),
    (0x309B, 0x309C), (0x30A0, 0x30A0), (0x30FB, 0x30FC), (0xFF00, 0xFF20), (0xFF3B, 0xFF40), (0xFF5B, 0xFF65),
    (0xFF70, 0xFF70), (0xFFE0, 0xFFEE), (0x1F000, 0x1FAFF),
];

fn match_class(
    ch: char,
    items: &[ClassItem],
    negated: bool,
    icase: bool,
    budget: &mut ExecBudget,
) -> Result<bool, String> {
    let mut hit = false;
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 && (idx & 3) == 0 {
            budget.tick()?;
        }
        let ok = match *item {
            ClassItem::Single(t) => char_eq(ch, t, icase),
            ClassItem::Surrogate => false,
            ClassItem::Range(lo, hi) => {
                if !icase {
                    ch >= lo && ch <= hi
                } else {
                    let flip = if ch.is_ascii_lowercase() {
                        ch.to_ascii_uppercase()
                    } else if ch.is_ascii_uppercase() {
                        ch.to_ascii_lowercase()
                    } else {
                        ch
                    };
                    (ch >= lo && ch <= hi) || (flip >= lo && flip <= hi)
                }
            }
            ClassItem::Digit => ch.is_ascii_digit(),
            ClassItem::NonDigit => !ch.is_ascii_digit(),
            ClassItem::Word => is_word_char(ch),
            ClassItem::NonWord => !is_word_char(ch),
            ClassItem::Space => ch.is_whitespace(),
            ClassItem::NonSpace => !ch.is_whitespace(),
            ClassItem::UnicodeProp { prop, negated: pneg } => {
                let matched = prop.matches(ch);
                if pneg { !matched } else { matched }
            }
        };
        if ok {
            hit = true;
            break;
        }
    }
    Ok(if negated { !hit } else { hit })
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

    #[test]
    fn lookbehind_and_named_group_detection() {
        let pos = JsRegex::compile(r"(?<=\$)\d+", RegexFlags::default()).unwrap();
        assert!(!pos.has_named_groups());
        let m = pos.exec_at("price $42 end", 0).unwrap().unwrap();
        assert_eq!(m.groups[0].as_deref(), Some("42"));
        assert_eq!(m.start, 7);
        assert!(!pos.is_match("42"));

        let neg = JsRegex::compile(r"(?<!foo)bar", RegexFlags::default()).unwrap();
        assert!(!neg.has_named_groups());
        assert_eq!(neg.exec_at("foobar bazbar", 0).unwrap().unwrap().start, 10);
        assert_eq!(neg.exec_at("bar", 0).unwrap().unwrap().start, 0);

        let var = JsRegex::compile(r"(?<=\d+)a", RegexFlags::default()).unwrap();
        assert!(!var.has_named_groups());
        assert_eq!(var.exec_at("xx123a", 0).unwrap().unwrap().start, 5);
        assert!(!var.is_match("xxa"));

        let alt = JsRegex::compile(r"(?<=a|ab)c", RegexFlags::default()).unwrap();
        assert_eq!(alt.exec_at("abc", 0).unwrap().unwrap().start, 2);

        let cap = JsRegex::compile(r"(?<=(\d+))x", RegexFlags::default()).unwrap();
        let cm = cap.exec_at("123x", 0).unwrap().unwrap();
        assert_eq!(cm.groups[0].as_deref(), Some("x"));
        assert_eq!(cm.groups[1].as_deref(), Some("123"));

        let named = JsRegex::compile(r"(?<x>\d+)", RegexFlags::default()).unwrap();
        assert!(named.has_named_groups());
        let nm = named.exec_at("ab99", 0).unwrap().unwrap();
        assert_eq!(nm.named.get("x").and_then(|v| v.as_deref()), Some("99"));

        let long_input = format!("{}$77", "a".repeat(1200));
        let lm = pos.exec_at(&long_input, 0).unwrap().unwrap();
        assert_eq!(lm.groups[0].as_deref(), Some("77"));
    }

    #[test]
    fn unicode_property_escapes() {
        for table in [
            CAT_LT, CAT_LM, CAT_ND, CAT_Z, CAT_CF, CAT_P, CAT_S, CAT_M,
            EMOJI_RANGES, SCRIPT_LATIN, SCRIPT_HAN, SCRIPT_HIRAGANA,
            SCRIPT_KATAKANA, SCRIPT_CYRILLIC, SCRIPT_GREEK, SCRIPT_ARABIC,
            SCRIPT_HEBREW, SCRIPT_HANGUL, SCRIPT_DEVANAGARI, SCRIPT_THAI,
            SCRIPT_COMMON,
        ] {
            for w in table.windows(2) {
                assert!(w[0].0 <= w[0].1 && w[0].1 < w[1].0, "unsorted range: {:?}", w);
            }
            if let Some(last) = table.last() {
                assert!(last.0 <= last.1);
            }
        }

        let letters = JsRegex::compile(r"\p{L}+", RegexFlags::default()).unwrap();
        assert_eq!(letters.exec_at("123héllo!", 0).unwrap().unwrap().groups[0].as_deref(), Some("héllo"));
        assert_eq!(letters.exec_at("  日本語!", 0).unwrap().unwrap().groups[0].as_deref(), Some("日本語"));

        let digits = JsRegex::compile(r"\p{Nd}+", RegexFlags::default()).unwrap();
        assert_eq!(digits.exec_at("a42b", 0).unwrap().unwrap().groups[0].as_deref(), Some("42"));
        assert_eq!(digits.exec_at("x٠١٢y", 0).unwrap().unwrap().groups[0].as_deref(), Some("٠١٢"));

        let non_ascii = JsRegex::compile(r"\P{ASCII}+", RegexFlags::default()).unwrap();
        assert_eq!(non_ascii.exec_at("hi café!", 0).unwrap().unwrap().groups[0].as_deref(), Some("é"));

        let han = JsRegex::compile(r"\p{Script=Han}+", RegexFlags::default()).unwrap();
        assert_eq!(han.exec_at("abc漢字def", 0).unwrap().unwrap().groups[0].as_deref(), Some("漢字"));

        let sc_latin = JsRegex::compile(r"\p{sc=latin}+", RegexFlags::default()).unwrap();
        assert_eq!(sc_latin.exec_at("123écl", 0).unwrap().unwrap().groups[0].as_deref(), Some("écl"));

        let alnum = JsRegex::compile(r"[\p{L}\p{N}]+", RegexFlags::default()).unwrap();
        assert_eq!(alnum.exec_at("--ab12é--", 0).unwrap().unwrap().groups[0].as_deref(), Some("ab12é"));

        let emoji = JsRegex::compile(r"\p{Emoji}+", RegexFlags::default()).unwrap();
        assert_eq!(emoji.exec_at("hi 😀☀!", 0).unwrap().unwrap().groups[0].as_deref(), Some("😀☀"));
        assert!(!emoji.is_match("abcdef"));
        assert!(emoji.is_match("1#0*"));

        let neg_cls = JsRegex::compile(r"[^\p{ASCII}]+", RegexFlags::default()).unwrap();
        assert_eq!(neg_cls.exec_at("aβγb", 0).unwrap().unwrap().groups[0].as_deref(), Some("βγ"));

        assert!(JsRegex::compile(r"\p{Lu}", RegexFlags::default()).unwrap().is_match("Ä"));
        assert!(JsRegex::compile(r"\p{Ll}", RegexFlags::default()).unwrap().is_match("ä"));
        assert!(JsRegex::compile(r"\p{Lt}", RegexFlags::default()).unwrap().is_match("ǅ"));
        assert!(JsRegex::compile(r"\p{Lm}", RegexFlags::default()).unwrap().is_match("ʰ"));
        assert!(JsRegex::compile(r"\p{Lo}", RegexFlags::default()).unwrap().is_match("漢"));
        assert!(JsRegex::compile(r"\p{P}", RegexFlags::default()).unwrap().is_match("—"));
        assert!(JsRegex::compile(r"\p{S}", RegexFlags::default()).unwrap().is_match("€"));
        assert!(JsRegex::compile(r"\p{Z}", RegexFlags::default()).unwrap().is_match("\u{00A0}"));
        assert!(JsRegex::compile(r"\p{C}", RegexFlags::default()).unwrap().is_match("\u{200D}"));
        assert!(JsRegex::compile(r"\p{M}", RegexFlags::default()).unwrap().is_match("\u{0301}"));
        assert!(JsRegex::compile(r"\p{ASCII_Hex_Digit}", RegexFlags::default()).unwrap().is_match("f"));
        assert!(JsRegex::compile(r"\p{Alpha}", RegexFlags::default()).unwrap().is_match("Ж"));
        assert!(JsRegex::compile(r"\p{Script=Hiragana}", RegexFlags::default()).unwrap().is_match("あ"));
        assert!(JsRegex::compile(r"\p{Script=Katakana}", RegexFlags::default()).unwrap().is_match("ア"));
        assert!(JsRegex::compile(r"\p{Script=Cyrillic}", RegexFlags::default()).unwrap().is_match("Д"));
        assert!(JsRegex::compile(r"\p{Script=Greek}", RegexFlags::default()).unwrap().is_match("Ω"));
        assert!(JsRegex::compile(r"\p{Script=Arabic}", RegexFlags::default()).unwrap().is_match("ع"));
        assert!(JsRegex::compile(r"\p{Script=Hebrew}", RegexFlags::default()).unwrap().is_match("א"));
        assert!(JsRegex::compile(r"\p{Script=Hangul}", RegexFlags::default()).unwrap().is_match("한"));
        assert!(JsRegex::compile(r"\p{Script=Devanagari}", RegexFlags::default()).unwrap().is_match("ह"));
        assert!(JsRegex::compile(r"\p{Script=Thai}", RegexFlags::default()).unwrap().is_match("ก"));
        assert!(JsRegex::compile(r"\p{Script=Common}", RegexFlags::default()).unwrap().is_match("5"));
        assert!(!JsRegex::compile(r"\p{Script=Common}", RegexFlags::default()).unwrap().is_match("a"));

        assert!(JsRegex::compile(r"\p{L", RegexFlags::default()).is_err());
        assert!(JsRegex::compile(r"\pL", RegexFlags::default()).is_err());
        assert!(JsRegex::compile(r"\p{Unknown_Prop}", RegexFlags::default()).is_err());
        assert!(JsRegex::compile(r"\p{Script=Martian}", RegexFlags::default()).is_err());

        for table in [ID_START_ADD, ID_START_SUB, ID_CONT_ADD, CAT_ME, CAT_PC, CAT_PD, CAT_PO, CAT_SC, CAT_MC_ME, EXT_PICTOGRAPHIC, EMOJI_COMPONENT, EMOJI_PRESENTATION, EMOJI_MODIFIER_BASE] {
            for w in table.windows(2) {
                assert!(w[0].0 <= w[0].1 && w[0].1 < w[1].0, "unsorted range: {:?}", w);
            }
            if let Some(last) = table.last() {
                assert!(last.0 <= last.1);
            }
        }
    }

    #[test]
    fn iterative_repeat_large_input_no_stack_overflow() {
        let big = "a1\n".repeat(12_000);
        let re = JsRegex::compile(r"[\s\S]+", RegexFlags::default()).unwrap();
        let m = re.exec_at(&big, 0).unwrap().unwrap();
        assert_eq!(m.start, 0);
        assert_eq!(m.end, big.len());

        let words = "word".repeat(10_000);
        let w_re = JsRegex::compile(r"\w+", RegexFlags::default()).unwrap();
        assert_eq!(w_re.exec_at(&words, 0).unwrap().unwrap().end, words.len());

        let dots = "x".repeat(40_000);
        let d_re = JsRegex::compile(r".+x", RegexFlags::default()).unwrap();
        assert_eq!(d_re.exec_at(&dots, 0).unwrap().unwrap().end, dots.len());

        let lazy_re = JsRegex::compile(r"a+?b", RegexFlags::default()).unwrap();
        let lazy_in = format!("{}b", "a".repeat(35_000));
        assert_eq!(lazy_re.exec_at(&lazy_in, 0).unwrap().unwrap().end, lazy_in.len());

        let multi = "ab ".repeat(5_000);
        let find_re = JsRegex::compile(r"ab", RegexFlags::parse("g").unwrap()).unwrap();
        assert_eq!(find_re.find_all(&multi).unwrap().len(), 5_000);
    }

    #[test]
    fn surrogates_icase_ranges_and_extra_escapes() {
        let surr = JsRegex::compile(r"[\uD800-\uDBFF][\uDC00-\uDFFF]", RegexFlags::default()).unwrap();
        assert!(!surr.is_match("hello"));
        let span_surr = JsRegex::compile(r"[\uD700-\uD900]", RegexFlags::default()).unwrap();
        assert!(span_surr.is_match("\u{D7FF}"));
        assert!(!span_surr.is_match("\u{E000}"));
        assert!(JsRegex::compile(r"[^\uD800-\uDFFF]", RegexFlags::default()).unwrap().is_match("a"));

        let za = JsRegex::compile(r"[Z-a]", RegexFlags::parse("i").unwrap()).unwrap();
        assert!(za.is_match("z"));
        assert!(za.is_match("a"));
        assert!(za.is_match("_"));
        assert!(!za.is_match("b"));

        let a_us = JsRegex::compile(r"[A-_]", RegexFlags::parse("i").unwrap()).unwrap();
        assert!(a_us.is_match("a"));
        assert!(a_us.is_match("z"));
        assert!(a_us.is_match("_"));

        let ws = JsRegex::compile(r"\p{White_Space}+", RegexFlags::default()).unwrap();
        assert_eq!(ws.exec_at("a\u{00A0}\t b", 0).unwrap().unwrap().groups[0].as_deref(), Some("\u{00A0}\t "));
        assert!(JsRegex::compile(r"\p{ID_Start}", RegexFlags::default()).unwrap().is_match("é"));
        assert!(!JsRegex::compile(r"\p{ID_Start}", RegexFlags::default()).unwrap().is_match("1"));
        assert!(JsRegex::compile(r"\p{ID_Continue}", RegexFlags::default()).unwrap().is_match("1"));
        assert!(JsRegex::compile(r"\p{Extended_Pictographic}", RegexFlags::default()).unwrap().is_match("🚀"));
        assert!(JsRegex::compile(r"\p{Hex_Digit}", RegexFlags::default()).unwrap().is_match("Ｆ"));
        assert!(JsRegex::compile(r"\p{Sc}", RegexFlags::default()).unwrap().is_match("€"));
        assert!(JsRegex::compile(r"\p{Pc}", RegexFlags::default()).unwrap().is_match("_"));
        assert!(JsRegex::compile(r"\p{Pd}", RegexFlags::default()).unwrap().is_match("—"));
        assert!(JsRegex::compile(r"\p{Po}", RegexFlags::default()).unwrap().is_match("!"));
        assert!(JsRegex::compile(r"\p{Cc}", RegexFlags::default()).unwrap().is_match("\x07"));
        assert!(JsRegex::compile(r"\p{Cf}", RegexFlags::default()).unwrap().is_match("\u{200B}"));
        assert!(JsRegex::compile(r"\p{Mn}", RegexFlags::default()).unwrap().is_match("\u{0301}"));

        let kbr = JsRegex::compile(r"(?<w>\w+)-\k<w>", RegexFlags::default()).unwrap();
        assert!(kbr.is_match("hi-hi"));
        assert!(!kbr.is_match("hi-ho"));

        let bs = JsRegex::compile(r"[\b]", RegexFlags::default()).unwrap();
        assert!(bs.is_match("\x08"));
        assert!(!bs.is_match("b"));

        let lx = JsRegex::compile(r"\xZZ", RegexFlags::default()).unwrap();
        assert!(lx.is_match("xZZ"));
        let lu = JsRegex::compile(r"\u123", RegexFlags::default()).unwrap();
        assert!(lu.is_match("u123"));
        let lub = JsRegex::compile(r"\u{xyz}", RegexFlags::default()).unwrap();
        assert!(lub.is_match("u{xyz}"));
        assert!(JsRegex::compile(r"\u{41}", RegexFlags::default()).unwrap().is_match("A"));

        let cls = JsRegex::compile(r"[a-\d]+", RegexFlags::default()).unwrap();
        assert!(cls.is_match("a-5"));
        assert!(!cls.is_match("b"));
    }

    #[test]
    fn rejects_excessive_group_nesting_without_stack_overflow() {
        let deep = format!("{}a{}", "(?:".repeat(3000), ")".repeat(3000));
        let err = JsRegex::compile(&deep, RegexFlags::default()).unwrap_err();
        assert!(err.contains("nesting too deep"));

        let deep_la = format!("{}a{}", "(?=".repeat(200), ")".repeat(200));
        assert!(JsRegex::compile(&deep_la, RegexFlags::default()).is_err());

        let at_limit = format!("{}a{}", "(?:".repeat(MAX_REGEX_DEPTH), ")".repeat(MAX_REGEX_DEPTH));
        let re = JsRegex::compile(&at_limit, RegexFlags::default()).unwrap();
        assert!(re.is_match("a"));

        let sequential = "(?:a)".repeat(200);
        assert!(JsRegex::compile(&sequential, RegexFlags::default()).is_ok());
    }

    #[test]
    fn deep_runtime_repeat_and_long_seq_do_not_overflow_stack() {
        let ab_5000 = "ab".repeat(5_000);
        let re_ab = JsRegex::compile(r"(?:ab)*", RegexFlags::default()).unwrap();
        let m_ab = re_ab.exec_at(&ab_5000, 0).unwrap().unwrap();
        assert_eq!((m_ab.start, m_ab.end), (0, ab_5000.len()));

        let ab_lazy_in = format!("{ab_5000}c");
        let re_ab_lazy = JsRegex::compile(r"(?:ab)*?c", RegexFlags::default()).unwrap();
        let m_lazy = re_ab_lazy.exec_at(&ab_lazy_in, 0).unwrap().unwrap();
        assert_eq!((m_lazy.start, m_lazy.end), (0, ab_lazy_in.len()));

        let a_5000 = "a".repeat(5_000);
        let re_seq = JsRegex::compile(&a_5000, RegexFlags::default()).unwrap();
        let m_seq = re_seq.exec_at(&a_5000, 0).unwrap().unwrap();
        assert_eq!((m_seq.start, m_seq.end), (0, a_5000.len()));

        let re_cap_rep = JsRegex::compile(r"(a)*", RegexFlags::default()).unwrap();
        let m_cap = re_cap_rep.exec_at(&a_5000, 0).unwrap().unwrap();
        assert_eq!((m_cap.start, m_cap.end), (0, a_5000.len()));
        assert_eq!(m_cap.groups[1].as_deref(), Some("a"));

        let re_ambig = JsRegex::compile(r"^(?:a|ab)*$", RegexFlags::default()).unwrap();
        assert!(re_ambig.is_match("ab"));
        assert!(re_ambig.is_match("aab"));

        let re_nested = JsRegex::compile(r"(?:a+)+b", RegexFlags::default()).unwrap();
        let _ = re_nested.exec_at(&a_5000, 0);
    }

    #[test]
    fn pass7_iterative_repeat_arbitrary_inner_and_semantics() {
        let escaped_re = JsRegex::compile(r#""(?:\\.|[^"\\])*""#, RegexFlags::default()).unwrap();
        let quoted = format!("\"{}\"", r#"abc\"def\\"#.repeat(60));
        assert!(quoted.len() > 500);
        let m_q = escaped_re.exec_at(&quoted, 0).unwrap().unwrap();
        assert_eq!((m_q.start, m_q.end), (0, quoted.len()));

        let cap_re = JsRegex::compile(r"(a)+", RegexFlags::default()).unwrap();
        let a_500 = "a".repeat(500);
        let m_a = cap_re.exec_at(&a_500, 0).unwrap().unwrap();
        assert_eq!((m_a.start, m_a.end), (0, 500));
        assert_eq!(m_a.groups[1].as_deref(), Some("a"));

        let alt_re = JsRegex::compile(r"(?:ab|cd){1,300}", RegexFlags::default()).unwrap();
        let abcd_600 = "abcd".repeat(150);
        let m_alt = alt_re.exec_at(&abcd_600, 0).unwrap().unwrap();
        assert_eq!((m_alt.start, m_alt.end), (0, abcd_600.len()));

        let var_alt_re = JsRegex::compile(r"(?:a|bc){1,300}", RegexFlags::default()).unwrap();
        let abc_450 = "abc".repeat(150);
        let m_var = var_alt_re.exec_at(&abc_450, 0).unwrap().unwrap();
        assert_eq!((m_var.start, m_var.end), (0, abc_450.len()));

        let lazy_cap = JsRegex::compile(r"(a)+?b", RegexFlags::default()).unwrap();
        let lazy_in = format!("{a_500}b");
        let m_lazy = lazy_cap.exec_at(&lazy_in, 0).unwrap().unwrap();
        assert_eq!((m_lazy.start, m_lazy.end), (0, lazy_in.len()));
        assert_eq!(m_lazy.groups[1].as_deref(), Some("a"));

        let reset_re = JsRegex::compile(r"(?:(a)|b)+", RegexFlags::default()).unwrap();
        let m_ab = reset_re.exec_at("ab", 0).unwrap().unwrap();
        assert_eq!(m_ab.groups[0].as_deref(), Some("ab"));
        assert_eq!(m_ab.groups[1], None);
        let m_ac = reset_re.exec_at("ac", 0).unwrap().unwrap();
        assert_eq!(m_ac.groups[0].as_deref(), Some("a"));
        assert_eq!(m_ac.groups[1].as_deref(), Some("a"));

        let zw_re = JsRegex::compile(r"(a*)*", RegexFlags::default()).unwrap();
        let m_zw = zw_re.exec_at("aa", 0).unwrap().unwrap();
        assert_eq!(m_zw.groups[0].as_deref(), Some("aa"));
        assert_eq!(m_zw.groups[1].as_deref(), Some("aa"));

        let redos_re = JsRegex::compile(r"(a+)+b", RegexFlags::default()).unwrap();
        let redos_in = format!("{}c", "a".repeat(30));
        let err = redos_re.exec_at(&redos_in, 0).unwrap_err();
        assert!(err.contains("step limit"), "unexpected error: {err}");
    }

    #[test]
    fn pass8_regex_precomputed_metadata_and_metered_budget() {
        let haystack = "a".repeat(50_000);

        let det_pat = format!("a*(?:b{})", "a".repeat(50_000));
        let det_re = JsRegex::compile(&det_pat, RegexFlags::default()).unwrap();
        let det_err = det_re.exec_at(&haystack, 0).unwrap_err();
        assert!(det_err.contains("step limit"), "unexpected error: {det_err}");

        let lb_pat = format!("a*(?<=b{})", "a".repeat(50_000));
        let lb_re = JsRegex::compile(&lb_pat, RegexFlags::default()).unwrap();
        let lb_err = lb_re.exec_at(&haystack, 0).unwrap_err();
        assert!(lb_err.contains("step limit"), "unexpected error: {lb_err}");

        let empty_noncap_pat = format!(
            "a*{}b",
            format!("{}{}", "(?:".repeat(120), ")".repeat(120)).repeat(2_000)
        );
        let empty_re = JsRegex::compile(&empty_noncap_pat, RegexFlags::default()).unwrap();
        let empty_err = empty_re.exec_at(&haystack, 0).unwrap_err();
        assert!(empty_err.contains("step limit"), "unexpected error: {empty_err}");
    }

    #[test]
    fn pass9_backref_comparison_loops_metered() {
        let icase = RegexFlags::parse("i").unwrap();

        let det_re = JsRegex::compile(r"^(.{50000}).{0,20000}\1b$", icase).unwrap();
        let det_input = format!("{}{}", "É".repeat(50_000), "é".repeat(70_000));
        let det_err = det_re.exec_at(&det_input, 0).unwrap_err();
        assert!(det_err.contains("step limit"), "unexpected error: {det_err}");

        let vm_re = JsRegex::compile(r"^(.{50000})(?:(?=\1)){20000}b$", icase).unwrap();
        let vm_input = format!("{}{}", "É".repeat(50_000), "é".repeat(50_000));
        let vm_err = vm_re.exec_at(&vm_input, 0).unwrap_err();
        assert!(vm_err.contains("step limit"), "unexpected error: {vm_err}");
    }

    #[test]
    fn pass9_large_char_class_scan_metered() {
        let icase = RegexFlags::parse("i").unwrap();
        let pat = format!("[^{}]+", "É".repeat(50_000));
        let re = JsRegex::compile(&pat, icase).unwrap();
        let input = "ü".repeat(50_000);
        let err = re.exec_at(&input, 0).unwrap_err();
        assert!(err.contains("step limit"), "unexpected error: {err}");

        let small_re = JsRegex::compile(r"[^É]+", icase).unwrap();
        assert_eq!(
            small_re.exec_at("üüÉ", 0).unwrap().unwrap().groups[0].as_deref(),
            Some("üü")
        );
    }

    #[test]
    fn pass9_global_methods_share_exec_budget() {
        let re = JsRegex::compile(r"a*b|a", RegexFlags::parse("g").unwrap()).unwrap();
        let input = "a".repeat(38_000);

        let find_err = re.find_all(&input).unwrap_err();
        assert!(find_err.contains("step limit"), "unexpected find_all error: {find_err}");

        let rep_err = re.replace_with(&input, true, |_| "x".into()).unwrap_err();
        assert!(rep_err.contains("step limit"), "unexpected replace_with error: {rep_err}");

        let split_err = re.split(&input, None).unwrap_err();
        assert!(split_err.contains("step limit"), "unexpected split error: {split_err}");
    }

    #[test]
    fn phase6b_unicode_emoji_and_regional_indicator_properties() {
        let gsap = JsRegex::compile(
            r"\p{RI}\p{RI}|\p{Emoji}(\p{EMod}|\uFE0F\u20E3?|[\u{E0020}-\u{E007E}]+\u{E007F})?(\u200D\p{Emoji}(\p{EMod}|\uFE0F\u20E3?|[\u{E0020}-\u{E007E}]+\u{E007F})?)*",
            RegexFlags::parse("gu").unwrap(),
        )
        .unwrap();

        let matched = |input: &str| -> Vec<String> {
            gsap.find_all(input)
                .unwrap()
                .into_iter()
                .filter_map(|m| m.groups.into_iter().next().flatten())
                .collect()
        };

        assert_eq!(matched("Hello 🇺🇸 world"), vec!["🇺🇸"]);
        assert_eq!(matched("Wave 👋🏽 now"), vec!["👋🏽"]);
        assert_eq!(matched("Family 👨‍👩‍👧‍👦 ok"), vec!["👨‍👩‍👧‍👦"]);
        assert_eq!(matched("Tech 👩🏽‍💻!"), vec!["👩🏽‍💻"]);
        assert_eq!(matched("Keycaps 1️⃣ #️⃣ *️⃣"), vec!["1️⃣", "#️⃣", "*️⃣"]);
        assert_eq!(matched("Scotland 🏴󠁧󠁢󠁳󠁣󠁴󠁿 flag"), vec!["🏴󠁧󠁢󠁳󠁣󠁴󠁿"]);
        assert_eq!(matched("Sun ☀️ heart ❤️"), vec!["☀️", "❤️"]);
        assert_eq!(matched("plain text"), Vec::<String>::new());

        let ri = JsRegex::compile(r"\p{Regional_Indicator}", RegexFlags::parse("u").unwrap()).unwrap();
        assert!(ri.is_match("🇺"));
        assert!(ri.is_match("🇸"));
        assert!(!ri.is_match("A"));
        assert!(!ri.is_match("😀"));

        let emod = JsRegex::compile(r"\p{Emoji_Modifier}", RegexFlags::parse("u").unwrap()).unwrap();
        assert!(emod.is_match("\u{1F3FB}"));
        assert!(emod.is_match("\u{1F3FD}"));
        assert!(emod.is_match("\u{1F3FF}"));
        assert!(!emod.is_match("👋"));

        let ecomp = JsRegex::compile(r"\p{Emoji_Component}", RegexFlags::parse("u").unwrap()).unwrap();
        for ch in ["#", "*", "0", "9", "\u{200D}", "\u{20E3}", "\u{FE0F}", "🇺", "\u{1F3FD}", "\u{1F9B0}", "\u{1F9B3}", "\u{E0067}", "\u{E007F}"] {
            assert!(ecomp.is_match(ch), "expected Emoji_Component match for {ch:?}");
        }
        assert!(!ecomp.is_match("a"));
        assert!(!ecomp.is_match("😀"));
        assert!(JsRegex::compile(r"\p{EComp}", RegexFlags::parse("u").unwrap()).unwrap().is_match("\u{1F9B1}"));

        let epres = JsRegex::compile(r"\p{Emoji_Presentation}", RegexFlags::parse("u").unwrap()).unwrap();
        assert!(epres.is_match("😀"));
        assert!(epres.is_match("🚀"));
        assert!(epres.is_match("🇺"));
        assert!(epres.is_match("⭐"));
        assert!(!epres.is_match("1"));
        assert!(!epres.is_match("#"));
        assert!(!epres.is_match("☀"));
        assert!(!epres.is_match("©"));
        assert!(!epres.is_match("abc"));
        assert!(JsRegex::compile(r"\p{EPres}", RegexFlags::parse("u").unwrap()).unwrap().is_match("🔥"));

        let extpict = JsRegex::compile(r"\p{Extended_Pictographic}", RegexFlags::parse("u").unwrap()).unwrap();
        assert!(extpict.is_match("😀"));
        assert!(extpict.is_match("☀"));
        assert!(extpict.is_match("©"));
        assert!(!extpict.is_match("1"));
        assert!(!extpict.is_match("🇺"));
        assert!(!extpict.is_match("\u{1F3FD}"));
        assert!(JsRegex::compile(r"\p{ExtPict}", RegexFlags::parse("u").unwrap()).unwrap().is_match("🚀"));

        let ebase = JsRegex::compile(r"\p{Emoji_Modifier_Base}", RegexFlags::parse("u").unwrap()).unwrap();
        assert!(ebase.is_match("👋"));
        assert!(ebase.is_match("👩"));
        assert!(ebase.is_match("☝"));
        assert!(ebase.is_match("✊"));
        assert!(ebase.is_match("🫶"));
        assert!(!ebase.is_match("😀"));
        assert!(!ebase.is_match("🚀"));
        assert!(!ebase.is_match("\u{1F3FD}"));
        assert!(!ebase.is_match("1"));
        assert!(JsRegex::compile(r"\p{EBase}", RegexFlags::parse("u").unwrap()).unwrap().is_match("👍"));

        let emoji = JsRegex::compile(r"\p{Emoji}", RegexFlags::parse("u").unwrap()).unwrap();
        for ch in ["#", "*", "0", "9", "©", "®", "🇺", "\u{1F3FD}", "😀", "☀"] {
            assert!(emoji.is_match(ch), "expected Emoji match for {ch:?}");
        }
        assert!(!emoji.is_match("a"));
        assert!(!emoji.is_match("!"));
        assert!(JsRegex::compile(r"\P{RI}", RegexFlags::parse("u").unwrap()).unwrap().is_match("A"));
        assert!(!JsRegex::compile(r"\P{RI}", RegexFlags::parse("u").unwrap()).unwrap().is_match("🇺"));
    }

    #[test]
    fn phase6c_capture_group_limit_supports_125_and_caps_at_256() {
        let alt_125 = (1..=125)
            .map(|i| format!("(chunk-{i})"))
            .collect::<Vec<_>>()
            .join("|");
        let alt_re = JsRegex::compile(&format!("^(?:{alt_125})$"), RegexFlags::default()).unwrap();
        let m_alt = alt_re.exec_at("chunk-125", 0).unwrap().unwrap();
        assert_eq!(m_alt.groups.len(), 126);
        assert_eq!(m_alt.groups[0].as_deref(), Some("chunk-125"));
        assert_eq!(m_alt.groups[125].as_deref(), Some("chunk-125"));
        assert!(m_alt.groups[1..125].iter().all(Option::is_none));

        let seq_125 = format!("{}(z)\\125", "(a)".repeat(124));
        let seq_re = JsRegex::compile(&seq_125, RegexFlags::default()).unwrap();
        let seq_in = format!("{}zz", "a".repeat(124));
        let m_seq = seq_re.exec_at(&seq_in, 0).unwrap().unwrap();
        assert_eq!(m_seq.groups.len(), 126);
        assert_eq!(m_seq.groups[1].as_deref(), Some("a"));
        assert_eq!(m_seq.groups[125].as_deref(), Some("z"));
        assert!(!seq_re.is_match(&format!("{}zx", "a".repeat(124))));

        let at_256 = "(a)".repeat(MAX_GROUPS);
        let re_256 = JsRegex::compile(&at_256, RegexFlags::default()).unwrap();
        let in_256 = "a".repeat(MAX_GROUPS);
        let m_256 = re_256.exec_at(&in_256, 0).unwrap().unwrap();
        assert_eq!(m_256.groups.len(), MAX_GROUPS + 1);
        assert_eq!(m_256.groups[MAX_GROUPS].as_deref(), Some("a"));

        let over_seq = "(a)".repeat(MAX_GROUPS + 1);
        let err_seq = JsRegex::compile(&over_seq, RegexFlags::default()).unwrap_err();
        assert!(err_seq.contains("too many capture groups"), "unexpected error: {err_seq}");

        let over_named: String = (0..=MAX_GROUPS).map(|i| format!("(?<g{i}>a)")).collect();
        let err_named = JsRegex::compile(&over_named, RegexFlags::default()).unwrap_err();
        assert!(err_named.contains("too many capture groups"), "unexpected error: {err_named}");

        let over_nested = format!("{}a{}", "(".repeat(MAX_GROUPS + 1), ")".repeat(MAX_GROUPS + 1));
        assert!(JsRegex::compile(&over_nested, RegexFlags::default()).is_err());
    }
}
