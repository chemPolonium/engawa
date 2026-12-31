//! Small dependency-free pattern matching helpers used for unified file
//! selection (`select`, `select-regex`, Scheme content predicates) and set
//! commands.

use std::collections::HashMap;

fn fold_char(ch: char, case_insensitive: bool) -> char {
    if case_insensitive {
        ch.to_lowercase().next().unwrap_or(ch)
    } else {
        ch
    }
}

fn chars_equal(left: char, right: char, case_insensitive: bool) -> bool {
    fold_char(left, case_insensitive) == fold_char(right, case_insensitive)
}

/// Match a file name/path against a shell-style wildcard pattern.
///
/// Supports `*`, `?`, and character classes (`[abc]`, `[a-z]`, `[!0-9]`).
/// Matching is case-insensitive when `case_insensitive` is true (the default
/// for `select` commands on Windows-style file names).
pub fn wildcard_match(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let chars: Vec<char> = text.chars().collect();
    let mut memo = HashMap::new();
    wildcard_inner(&pat, &chars, 0, 0, case_insensitive, &mut memo)
}

fn wildcard_inner(
    pat: &[char],
    text: &[char],
    pi: usize,
    ti: usize,
    case_insensitive: bool,
    memo: &mut HashMap<(usize, usize), bool>,
) -> bool {
    if let Some(&cached) = memo.get(&(pi, ti)) {
        return cached;
    }
    let result = if pi == pat.len() {
        ti == text.len()
    } else {
        match pat[pi] {
            '*' => {
                let mut next = pi + 1;
                while next < pat.len() && pat[next] == '*' {
                    next += 1;
                }
                wildcard_inner(pat, text, next, ti, case_insensitive, memo)
                    || (ti < text.len()
                        && wildcard_inner(pat, text, pi, ti + 1, case_insensitive, memo))
            }
            '?' => {
                ti < text.len() && wildcard_inner(pat, text, pi + 1, ti + 1, case_insensitive, memo)
            }
            '[' => {
                if let Some((matched, consumed)) =
                    wildcard_class(pat, pi, text.get(ti).copied(), case_insensitive)
                {
                    matched && wildcard_inner(pat, text, consumed, ti + 1, case_insensitive, memo)
                } else {
                    // No closing bracket: treat '[' as a literal.
                    ti < text.len()
                        && chars_equal('[', text[ti], case_insensitive)
                        && wildcard_inner(pat, text, pi + 1, ti + 1, case_insensitive, memo)
                }
            }
            literal => {
                ti < text.len()
                    && chars_equal(literal, text[ti], case_insensitive)
                    && wildcard_inner(pat, text, pi + 1, ti + 1, case_insensitive, memo)
            }
        }
    };
    memo.insert((pi, ti), result);
    result
}

fn wildcard_class(
    pat: &[char],
    start: usize,
    ch: Option<char>,
    case_insensitive: bool,
) -> Option<(bool, usize)> {
    let mut index = start + 1;
    let negated = if index < pat.len() && (pat[index] == '!' || pat[index] == '^') {
        index += 1;
        true
    } else {
        false
    };
    let class_start = index;
    let mut end = index;
    while end < pat.len() {
        if pat[end] == ']' && end > class_start {
            break;
        }
        end += 1;
    }
    if end >= pat.len() || pat[end] != ']' {
        return None;
    }
    let Some(ch) = ch else {
        return Some((false, end + 1));
    };
    let mut matched = false;
    let mut cursor = class_start;
    while cursor < end {
        let first = pat[cursor];
        if cursor + 2 < end && pat[cursor + 1] == '-' {
            let last = pat[cursor + 2];
            let folded = fold_char(ch, case_insensitive);
            let lo = fold_char(first, case_insensitive);
            let hi = fold_char(last, case_insensitive);
            if folded >= lo && folded <= hi {
                matched = true;
            }
            cursor += 3;
        } else {
            if chars_equal(ch, first, case_insensitive) {
                matched = true;
            }
            cursor += 1;
        }
    }
    Some((if negated { !matched } else { matched }, end + 1))
}

#[derive(Clone, Debug)]
struct CharClass {
    negated: bool,
    items: Vec<ClassItem>,
}

#[derive(Clone, Debug)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

impl CharClass {
    fn matches(&self, ch: char, case_insensitive: bool) -> bool {
        let matched = self.items.iter().any(|item| match item {
            ClassItem::Char(expected) => chars_equal(ch, *expected, case_insensitive),
            ClassItem::Range(lo, hi) => {
                let folded = fold_char(ch, case_insensitive);
                let lo = fold_char(*lo, case_insensitive);
                let hi = fold_char(*hi, case_insensitive);
                folded >= lo && folded <= hi
            }
            ClassItem::Digit => ch.is_ascii_digit(),
            ClassItem::NotDigit => !ch.is_ascii_digit(),
            ClassItem::Word => ch.is_ascii_alphanumeric() || ch == '_',
            ClassItem::NotWord => !(ch.is_ascii_alphanumeric() || ch == '_'),
            ClassItem::Space => ch.is_whitespace(),
            ClassItem::NotSpace => !ch.is_whitespace(),
        });
        if self.negated { !matched } else { matched }
    }
}

#[derive(Clone, Debug)]
enum RegexNode {
    Empty,
    Literal {
        ch: char,
        case_insensitive: bool,
    },
    Any,
    Class {
        class: CharClass,
        case_insensitive: bool,
    },
    StartAnchor,
    EndAnchor,
    Concat(Vec<RegexNode>),
    Alt(Vec<RegexNode>),
    Repeat {
        node: Box<RegexNode>,
        min: usize,
        max: Option<usize>,
    },
}

#[derive(Clone, Debug)]
enum CharMatcher {
    Literal {
        ch: char,
        case_insensitive: bool,
    },
    Any,
    Class {
        class: CharClass,
        case_insensitive: bool,
    },
}

impl CharMatcher {
    fn matches(&self, ch: char) -> bool {
        match self {
            CharMatcher::Literal {
                ch: expected,
                case_insensitive,
            } => chars_equal(ch, *expected, *case_insensitive),
            CharMatcher::Any => ch != '\n',
            CharMatcher::Class {
                class,
                case_insensitive,
            } => class.matches(ch, *case_insensitive),
        }
    }
}

#[derive(Clone, Debug)]
enum Inst {
    Char { matcher: CharMatcher, next: usize },
    Start { next: usize },
    End { next: usize },
    Jump { next: usize },
    Split { first: usize, second: usize },
    Match,
}

#[derive(Clone, Debug)]
struct Frag {
    start: usize,
    outs: Vec<(usize, u8)>,
}

/// A small compiled regular expression engine supporting common file and
/// content matching syntax: anchors (`^`, `$`), `.`, character classes,
/// escapes (`\d`, `\w`, `\s` and negations), grouping, alternation, and
/// `*`, `+`, `?`, `{m,n}` quantifiers plus inline `(?i)` flags.
#[derive(Clone, Debug)]
pub struct Regex {
    program: Vec<Inst>,
    start: usize,
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Self, String> {
        let mut parser = RegexParser {
            chars: pattern.chars().collect(),
            pos: 0,
            case_insensitive: false,
        };
        let node = parser.parse_alt()?;
        if parser.pos < parser.chars.len() {
            return Err(format!(
                "unexpected '{}' at position {}",
                parser.chars[parser.pos],
                parser.pos + 1
            ));
        }
        let mut program = Vec::new();
        let frag = compile_node(&node, &mut program)?;
        let match_index = program.len();
        program.push(Inst::Match);
        patch_outs(&mut program, &frag.outs, match_index)?;
        Ok(Self {
            program,
            start: frag.start,
        })
    }

    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len();
        let mut pending = vec![self.start];
        let mut seen = vec![false; self.program.len()];
        for pos in 0..=len {
            let mut active = Vec::new();
            seen.fill(false);
            let mut matched = false;
            for pc in pending.drain(..) {
                self.add_thread(pc, pos, len, &mut active, &mut seen, &mut matched);
            }
            if matched {
                return true;
            }
            if pos == len {
                break;
            }
            let Some(ch) = chars.get(pos).copied() else {
                break;
            };
            let mut next_pending = Vec::new();
            // Unanchored search: a fresh attempt can begin at every position.
            next_pending.push(self.start);
            for pc in active {
                if let Inst::Char { matcher, next } = &self.program[pc]
                    && matcher.matches(ch)
                {
                    next_pending.push(*next);
                }
            }
            pending = next_pending;
        }
        false
    }

    /// Find the leftmost match and return its character range
    /// `[start, end)`. Prefers the longest match at the earliest start.
    pub fn find_span(&self, text: &str) -> Option<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len();
        for start in 0..=len {
            if let Some(end) = self.match_end_from(&chars, start) {
                return Some((start, end));
            }
            if start == len {
                break;
            }
        }
        None
    }

    /// Find non-overlapping matches in order, returning character ranges.
    pub fn find_spans(&self, text: &str) -> Vec<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len();
        let mut spans = Vec::new();
        let mut search_from = 0usize;
        while search_from <= len {
            let found = (search_from..=len)
                .find_map(|start| self.match_end_from(&chars, start).map(|end| (start, end)));
            let Some((start, end)) = found else {
                break;
            };
            spans.push((start, end));
            search_from = if end > start { end } else { start + 1 };
        }
        spans
    }

    fn match_end_from(&self, chars: &[char], start: usize) -> Option<usize> {
        let len = chars.len();
        let width = len + 1;
        let mut visited = vec![false; self.program.len().saturating_mul(width)];
        let mut stack = vec![(self.start, start)];
        let mut best = None;
        while let Some((pc, pos)) = stack.pop() {
            if pc >= self.program.len() || pos > len {
                continue;
            }
            let key = pc * width + pos;
            if visited[key] {
                continue;
            }
            visited[key] = true;
            match &self.program[pc] {
                Inst::Match => {
                    best = Some(best.map_or(pos, |current: usize| current.max(pos)));
                }
                Inst::Char { matcher, next } => {
                    if pos < len && matcher.matches(chars[pos]) {
                        stack.push((*next, pos + 1));
                    }
                }
                Inst::Start { next } => {
                    if pos == 0 {
                        stack.push((*next, pos));
                    }
                }
                Inst::End { next } => {
                    if pos == len {
                        stack.push((*next, pos));
                    }
                }
                Inst::Jump { next } => stack.push((*next, pos)),
                Inst::Split { first, second } => {
                    stack.push((*second, pos));
                    stack.push((*first, pos));
                }
            }
        }
        best
    }

    fn add_thread(
        &self,
        mut pc: usize,
        pos: usize,
        len: usize,
        active: &mut Vec<usize>,
        seen: &mut [bool],
        matched: &mut bool,
    ) {
        loop {
            if pc >= self.program.len() || seen[pc] {
                return;
            }
            seen[pc] = true;
            match &self.program[pc] {
                Inst::Match => {
                    *matched = true;
                    return;
                }
                Inst::Char { .. } => {
                    active.push(pc);
                    return;
                }
                Inst::Jump { next } => {
                    pc = *next;
                }
                Inst::Start { next } => {
                    if pos == 0 {
                        pc = *next;
                    } else {
                        return;
                    }
                }
                Inst::End { next } => {
                    if pos == len {
                        pc = *next;
                    } else {
                        return;
                    }
                }
                Inst::Split { first, second } => {
                    self.add_thread(*first, pos, len, active, seen, matched);
                    pc = *second;
                }
            }
        }
    }
}

pub fn regex_is_match(pattern: &str, text: &str) -> Result<bool, String> {
    Ok(Regex::new(pattern)?.is_match(text))
}

struct RegexParser {
    chars: Vec<char>,
    pos: usize,
    case_insensitive: bool,
}

impl RegexParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_alt(&mut self) -> Result<RegexNode, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.remove(0))
        } else {
            Ok(RegexNode::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<RegexNode, String> {
        let mut nodes = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ')' || ch == '|' {
                break;
            }
            let atom = self.parse_atom()?;
            let atom = self.parse_quantifier(atom)?;
            nodes.push(atom);
        }
        if nodes.is_empty() {
            Ok(RegexNode::Empty)
        } else if nodes.len() == 1 {
            Ok(nodes.remove(0))
        } else {
            Ok(RegexNode::Concat(nodes))
        }
    }

    fn parse_atom(&mut self) -> Result<RegexNode, String> {
        let ch = self
            .next()
            .ok_or_else(|| "unexpected end of regular expression".to_string())?;
        match ch {
            '(' => {
                if self.peek() == Some('?') {
                    self.pos += 1;
                    if self.peek() == Some(':') {
                        self.pos += 1;
                        let node = self.parse_alt()?;
                        self.expect_char(')')?;
                        return Ok(node);
                    }
                    let saved = self.case_insensitive;
                    let mut enabling = true;
                    loop {
                        match self.peek() {
                            Some('i') => {
                                self.pos += 1;
                                self.case_insensitive = enabling;
                            }
                            Some('-') => {
                                self.pos += 1;
                                enabling = false;
                            }
                            Some(')') => {
                                self.pos += 1;
                                return Ok(RegexNode::Empty);
                            }
                            Some(':') => {
                                self.pos += 1;
                                let node = self.parse_alt()?;
                                self.expect_char(')')?;
                                self.case_insensitive = saved;
                                return Ok(node);
                            }
                            Some(other) => {
                                return Err(format!("unsupported regex group flag '{other}'"));
                            }
                            None => return Err("unterminated regex group".into()),
                        }
                    }
                }
                let node = self.parse_alt()?;
                self.expect_char(')')?;
                Ok(node)
            }
            '[' => self.parse_class(),
            '.' => Ok(RegexNode::Any),
            '^' => Ok(RegexNode::StartAnchor),
            '$' => Ok(RegexNode::EndAnchor),
            '\\' => self.parse_escape_node(),
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{ch}'")),
            other => Ok(RegexNode::Literal {
                ch: other,
                case_insensitive: self.case_insensitive,
            }),
        }
    }

    fn expect_char(&mut self, expected: char) -> Result<(), String> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected '{expected}' in regular expression"))
        }
    }

    fn parse_quantifier(&mut self, atom: RegexNode) -> Result<RegexNode, String> {
        let Some(ch) = self.peek() else {
            return Ok(atom);
        };
        let bounds = match ch {
            '*' => {
                self.pos += 1;
                Some((0usize, None))
            }
            '+' => {
                self.pos += 1;
                Some((1usize, None))
            }
            '?' => {
                self.pos += 1;
                Some((0usize, Some(1usize)))
            }
            '{' => {
                let saved = self.pos;
                self.pos += 1;
                let parsed = self.parse_brace_quantifier();
                if parsed.is_none() {
                    self.pos = saved;
                }
                parsed
            }
            _ => None,
        };
        let Some((min, max)) = bounds else {
            return Ok(atom);
        };
        if let Some(max) = max
            && max < min
        {
            return Err("invalid quantifier range".into());
        }
        if min > 128 || max.is_some_and(|max| max > 128) {
            return Err("repetition count too large (max 128)".into());
        }
        // Lazy quantifiers are accepted; greediness does not affect is_match.
        if self.peek() == Some('?') {
            self.pos += 1;
        }
        Ok(RegexNode::Repeat {
            node: Box::new(atom),
            min,
            max,
        })
    }

    fn parse_brace_quantifier(&mut self) -> Option<(usize, Option<usize>)> {
        let min = self.parse_number()?;
        if self.peek() == Some('}') {
            self.pos += 1;
            return Some((min, Some(min)));
        }
        if self.peek() != Some(',') {
            return None;
        }
        self.pos += 1;
        if self.peek() == Some('}') {
            self.pos += 1;
            return Some((min, None));
        }
        let max = self.parse_number()?;
        if self.peek() != Some('}') {
            return None;
        }
        self.pos += 1;
        Some((min, Some(max)))
    }

    fn parse_number(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut value = 0usize;
        while let Some(ch) = self.peek() {
            if !ch.is_ascii_digit() {
                break;
            }
            value = value
                .saturating_mul(10)
                .saturating_add((ch as u8 - b'0') as usize);
            self.pos += 1;
        }
        if self.pos == start { None } else { Some(value) }
    }

    fn parse_class(&mut self) -> Result<RegexNode, String> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let Some(ch) = self.next() else {
                return Err("unterminated character class".into());
            };
            if ch == ']' && !first {
                break;
            }
            first = false;
            let item = if ch == '\\' {
                self.parse_class_escape()?
            } else {
                ClassItem::Char(ch)
            };
            if let ClassItem::Char(start_char) = item {
                if self.peek() == Some('-')
                    && self
                        .chars
                        .get(self.pos + 1)
                        .is_some_and(|next| *next != ']')
                {
                    self.pos += 1;
                    let end = match self.next() {
                        Some('\\') => match self.parse_class_escape()? {
                            ClassItem::Char(ch) => ch,
                            ClassItem::Digit => '0',
                            _ => return Err("invalid character class range".into()),
                        },
                        Some(ch) => ch,
                        None => return Err("unterminated character class".into()),
                    };
                    if fold_char(start_char, self.case_insensitive)
                        > fold_char(end, self.case_insensitive)
                    {
                        return Err("invalid character class range".into());
                    }
                    items.push(ClassItem::Range(start_char, end));
                } else {
                    items.push(ClassItem::Char(start_char));
                }
            } else {
                items.push(item);
            }
        }
        Ok(RegexNode::Class {
            class: CharClass { negated, items },
            case_insensitive: self.case_insensitive,
        })
    }

    fn parse_escape_node(&mut self) -> Result<RegexNode, String> {
        let Some(ch) = self.next() else {
            return Err("trailing backslash in regular expression".into());
        };
        let class_item = match ch {
            'd' => Some(ClassItem::Digit),
            'D' => Some(ClassItem::NotDigit),
            'w' => Some(ClassItem::Word),
            'W' => Some(ClassItem::NotWord),
            's' => Some(ClassItem::Space),
            'S' => Some(ClassItem::NotSpace),
            _ => None,
        };
        if let Some(item) = class_item {
            return Ok(RegexNode::Class {
                class: CharClass {
                    negated: false,
                    items: vec![item],
                },
                case_insensitive: self.case_insensitive,
            });
        }
        let literal = match ch {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            other => other,
        };
        Ok(RegexNode::Literal {
            ch: literal,
            case_insensitive: self.case_insensitive,
        })
    }

    fn parse_class_escape(&mut self) -> Result<ClassItem, String> {
        let Some(ch) = self.next() else {
            return Err("trailing backslash in character class".into());
        };
        Ok(match ch {
            'd' => ClassItem::Digit,
            'D' => ClassItem::NotDigit,
            'w' => ClassItem::Word,
            'W' => ClassItem::NotWord,
            's' => ClassItem::Space,
            'S' => ClassItem::NotSpace,
            'n' => ClassItem::Char('\n'),
            'r' => ClassItem::Char('\r'),
            't' => ClassItem::Char('\t'),
            other => ClassItem::Char(other),
        })
    }
}

fn empty_frag(program: &mut Vec<Inst>) -> Frag {
    let index = program.len();
    program.push(Inst::Jump { next: 0 });
    Frag {
        start: index,
        outs: vec![(index, 0)],
    }
}

fn patch_outs(program: &mut [Inst], outs: &[(usize, u8)], target: usize) -> Result<(), String> {
    for &(index, slot) in outs {
        let Some(inst) = program.get_mut(index) else {
            return Err("internal regex program error".into());
        };
        match inst {
            Inst::Char { next, .. }
            | Inst::Start { next }
            | Inst::End { next }
            | Inst::Jump { next } => *next = target,
            Inst::Split { first, second } => {
                if slot == 0 {
                    *first = target;
                } else {
                    *second = target;
                }
            }
            Inst::Match => {}
        }
    }
    Ok(())
}

fn concat_frags(left: Option<Frag>, right: Frag, program: &mut [Inst]) -> Result<Frag, String> {
    if let Some(left) = left {
        patch_outs(program, &left.outs, right.start)?;
        Ok(Frag {
            start: left.start,
            outs: right.outs,
        })
    } else {
        Ok(right)
    }
}

fn compile_star(node: &RegexNode, program: &mut Vec<Inst>) -> Result<Frag, String> {
    let split = program.len();
    program.push(Inst::Split {
        first: 0,
        second: 0,
    });
    let body = compile_node(node, program)?;
    program[split] = Inst::Split {
        first: body.start,
        second: 0,
    };
    patch_outs(program, &body.outs, split)?;
    Ok(Frag {
        start: split,
        outs: vec![(split, 1)],
    })
}

fn compile_optional(node: &RegexNode, program: &mut Vec<Inst>) -> Result<Frag, String> {
    let body = compile_node(node, program)?;
    let split = program.len();
    program.push(Inst::Split {
        first: body.start,
        second: 0,
    });
    let mut outs = body.outs;
    outs.push((split, 1));
    Ok(Frag { start: split, outs })
}

fn compile_repeat(
    node: &RegexNode,
    min: usize,
    max: Option<usize>,
    program: &mut Vec<Inst>,
) -> Result<Frag, String> {
    let mut frag: Option<Frag> = None;
    for _ in 0..min {
        let next = compile_node(node, program)?;
        frag = Some(concat_frags(frag, next, program)?);
    }
    match max {
        None => {
            let tail = compile_star(node, program)?;
            concat_frags(frag, tail, program)
        }
        Some(max) => {
            for _ in min..max {
                let next = compile_optional(node, program)?;
                frag = Some(concat_frags(frag, next, program)?);
            }
            Ok(frag.unwrap_or_else(|| empty_frag(program)))
        }
    }
}

fn compile_node(node: &RegexNode, program: &mut Vec<Inst>) -> Result<Frag, String> {
    match node {
        RegexNode::Empty => Ok(empty_frag(program)),
        RegexNode::Literal {
            ch,
            case_insensitive,
        } => {
            let index = program.len();
            program.push(Inst::Char {
                matcher: CharMatcher::Literal {
                    ch: *ch,
                    case_insensitive: *case_insensitive,
                },
                next: 0,
            });
            Ok(Frag {
                start: index,
                outs: vec![(index, 0)],
            })
        }
        RegexNode::Any => {
            let index = program.len();
            program.push(Inst::Char {
                matcher: CharMatcher::Any,
                next: 0,
            });
            Ok(Frag {
                start: index,
                outs: vec![(index, 0)],
            })
        }
        RegexNode::Class {
            class,
            case_insensitive,
        } => {
            let index = program.len();
            program.push(Inst::Char {
                matcher: CharMatcher::Class {
                    class: class.clone(),
                    case_insensitive: *case_insensitive,
                },
                next: 0,
            });
            Ok(Frag {
                start: index,
                outs: vec![(index, 0)],
            })
        }
        RegexNode::StartAnchor => {
            let index = program.len();
            program.push(Inst::Start { next: 0 });
            Ok(Frag {
                start: index,
                outs: vec![(index, 0)],
            })
        }
        RegexNode::EndAnchor => {
            let index = program.len();
            program.push(Inst::End { next: 0 });
            Ok(Frag {
                start: index,
                outs: vec![(index, 0)],
            })
        }
        RegexNode::Concat(nodes) => {
            let mut frag: Option<Frag> = None;
            for node in nodes {
                let next = compile_node(node, program)?;
                frag = Some(concat_frags(frag, next, program)?);
            }
            Ok(frag.unwrap_or_else(|| empty_frag(program)))
        }
        RegexNode::Alt(branches) => {
            let mut iter = branches.iter();
            let Some(first) = iter.next() else {
                return Ok(empty_frag(program));
            };
            let mut frag = compile_node(first, program)?;
            for branch in iter {
                let right = compile_node(branch, program)?;
                let split = program.len();
                program.push(Inst::Split {
                    first: frag.start,
                    second: right.start,
                });
                let mut outs = frag.outs;
                outs.extend(right.outs);
                frag = Frag { start: split, outs };
            }
            Ok(frag)
        }
        RegexNode::Repeat { node, min, max } => compile_repeat(node, *min, *max, program),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matches_stars_questions_ranges_and_negation() {
        assert!(wildcard_match("*.rs", "main.rs", true));
        assert!(wildcard_match("*.RS", "main.rs", true));
        assert!(!wildcard_match("*.rs", "main.py", true));
        assert!(wildcard_match("file?.txt", "file1.txt", false));
        assert!(!wildcard_match("file?.txt", "file10.txt", false));
        assert!(wildcard_match("[ab]*.txt", "alpha.txt", false));
        assert!(wildcard_match("[!0-9]*.txt", "alpha.txt", false));
        assert!(!wildcard_match("[!0-9]*.txt", "1alpha.txt", false));
        assert!(wildcard_match("a[0-9]z", "a5z", false));
        assert!(wildcard_match("*", "anything", false));
        assert!(wildcard_match("literal[", "literal[", false));
    }

    #[test]
    fn regex_matches_common_patterns_and_anchors() {
        assert!(Regex::new(r"^foo\d+\.rs$").unwrap().is_match("foo12.rs"));
        assert!(!Regex::new(r"^foo\d+\.rs$").unwrap().is_match("xfoo12.rs"));
        assert!(Regex::new(r"bar").unwrap().is_match("foobar"));
        assert!(Regex::new(r"^(foo|bar)$").unwrap().is_match("bar"));
        assert!(!Regex::new(r"^(foo|bar)$").unwrap().is_match("foobar"));
        assert!(Regex::new(r"[a-z]+_\w+").unwrap().is_match("my_file"));
        assert!(Regex::new(r"^a{2,3}$").unwrap().is_match("aaa"));
        assert!(!Regex::new(r"^a{2,3}$").unwrap().is_match("aaaa"));
        assert!(Regex::new(r"(?i)\.rs$").unwrap().is_match("MAIN.RS"));
        assert!(Regex::new(r"^\s*$").unwrap().is_match("   "));
        assert!(Regex::new(r"colou?r").unwrap().is_match("color"));
        assert!(Regex::new(r"colou?r").unwrap().is_match("colour"));
        assert!(Regex::new(r"[^0-9]+").unwrap().is_match("123abc"));
        assert!(Regex::new("").unwrap().is_match("anything"));
        assert!(Regex::new(r"a*").unwrap().is_match("zzz"));
    }

    #[test]
    fn regex_reports_invalid_patterns() {
        assert!(Regex::new("(abc").is_err());
        assert!(Regex::new("[abc").is_err());
        assert!(Regex::new("a{3,2}").is_err());
        assert!(Regex::new("*abc").is_err());
        assert!(Regex::new("abc\\").is_err());
    }

    #[test]
    fn regex_find_span_reports_character_positions() {
        let regex = Regex::new(r"\d+").unwrap();
        assert_eq!(regex.find_span("abc 12345 x"), Some((4, 9)));
        let anchored = Regex::new(r"^foo").unwrap();
        assert_eq!(anchored.find_span("bar foo"), None);
        assert_eq!(anchored.find_span("foo bar"), Some((0, 3)));
        let alternation = Regex::new(r"needle|haystack").unwrap();
        assert_eq!(alternation.find_span("a haystack here"), Some((2, 10)));
        let case_insensitive = Regex::new(r"(?i)needle").unwrap();
        assert_eq!(
            case_insensitive.find_span("alpha NEEDLE omega"),
            Some((6, 12))
        );
        // Character (not byte) offsets for non-ASCII text.
        assert_eq!(
            Regex::new(r"needle").unwrap().find_span("é needle"),
            Some((2, 8))
        );
    }
}
