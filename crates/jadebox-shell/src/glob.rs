//! Glob patterns (`*`, `?`, `[...]`) and brace expansion (`{a,b}`, `{1..5}`).
//!
//! Patterns are sequences of `(char, active)`: characters that came from
//! quoted text are inactive and only match themselves.

use crate::ast::{Word, WordPart};

pub type PatChar = (char, bool);

#[derive(Debug, Clone)]
enum Tok {
    Lit(char),
    Any,
    Star,
    Class { negate: bool, items: Vec<ClassItem> },
}

#[derive(Debug, Clone)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Named(String),
}

/// Pattern from a plain string where every char is active.
pub fn active(s: &str) -> Vec<PatChar> {
    s.chars().map(|c| (c, true)).collect()
}

/// True if the pattern contains an active wildcard.
pub fn has_wildcard(p: &[PatChar]) -> bool {
    p.iter().any(|&(c, a)| a && matches!(c, '*' | '?' | '['))
}

fn compile(p: &[PatChar]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < p.len() {
        let (c, a) = p[i];
        if !a {
            out.push(Tok::Lit(c));
            i += 1;
            continue;
        }
        match c {
            '*' => {
                if !matches!(out.last(), Some(Tok::Star)) {
                    out.push(Tok::Star);
                }
                i += 1;
            }
            '?' => {
                out.push(Tok::Any);
                i += 1;
            }
            '[' => match parse_class(p, i + 1) {
                Some((tok, next)) => {
                    out.push(tok);
                    i = next;
                }
                None => {
                    out.push(Tok::Lit('['));
                    i += 1;
                }
            },
            '\\' if i + 1 < p.len() => {
                out.push(Tok::Lit(p[i + 1].0));
                i += 2;
            }
            _ => {
                out.push(Tok::Lit(c));
                i += 1;
            }
        }
    }
    out
}

fn parse_class(p: &[PatChar], mut i: usize) -> Option<(Tok, usize)> {
    let mut negate = false;
    if i < p.len() && p[i].1 && (p[i].0 == '!' || p[i].0 == '^') {
        negate = true;
        i += 1;
    }
    let mut items = Vec::new();
    let mut first = true;
    while i < p.len() {
        let c = p[i].0;
        if c == ']' && !first {
            return Some((Tok::Class { negate, items }, i + 1));
        }
        first = false;
        if c == '[' && i + 1 < p.len() && p[i + 1].0 == ':' {
            let rest: String = p[i + 2..].iter().map(|x| x.0).collect();
            if let Some(end) = rest.find(":]") {
                items.push(ClassItem::Named(rest[..end].to_string()));
                i += 2 + end + 2;
                continue;
            }
        }
        if i + 2 < p.len() && p[i + 1].0 == '-' && p[i + 2].0 != ']' {
            items.push(ClassItem::Range(c, p[i + 2].0));
            i += 3;
        } else {
            items.push(ClassItem::Char(c));
            i += 1;
        }
    }
    None
}

fn class_match(items: &[ClassItem], c: char) -> bool {
    items.iter().any(|it| match it {
        ClassItem::Char(x) => *x == c,
        ClassItem::Range(a, b) => *a <= c && c <= *b,
        ClassItem::Named(n) => match n.as_str() {
            "alpha" => c.is_alphabetic(),
            "digit" => c.is_ascii_digit(),
            "alnum" => c.is_alphanumeric(),
            "upper" => c.is_uppercase(),
            "lower" => c.is_lowercase(),
            "space" => c.is_whitespace(),
            "blank" => c == ' ' || c == '\t',
            "punct" => c.is_ascii_punctuation(),
            "xdigit" => c.is_ascii_hexdigit(),
            "cntrl" => c.is_control(),
            "print" => !c.is_control(),
            "graph" => !c.is_control() && !c.is_whitespace(),
            _ => false,
        },
    })
}

fn tok_match(t: &Tok, c: char) -> bool {
    match t {
        Tok::Lit(x) => *x == c,
        Tok::Any => true,
        Tok::Class { negate, items } => class_match(items, c) != *negate,
        Tok::Star => true,
    }
}

fn match_toks(toks: &[Tok], text: &[char]) -> bool {
    let (mut ti, mut si) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while si < text.len() {
        if ti < toks.len() {
            if let Tok::Star = toks[ti] {
                star = Some((ti, si));
                ti += 1;
                continue;
            }
            if tok_match(&toks[ti], text[si]) {
                ti += 1;
                si += 1;
                continue;
            }
        }
        match star {
            Some((st, ss)) => {
                ti = st + 1;
                si = ss + 1;
                star = Some((st, ss + 1));
            }
            None => return false,
        }
    }
    toks[ti..].iter().all(|t| matches!(t, Tok::Star))
}

/// Whole-string match.
pub fn matches(p: &[PatChar], text: &str) -> bool {
    let toks = compile(p);
    let chars: Vec<char> = text.chars().collect();
    match_toks(&toks, &chars)
}

/// Lengths (in chars) of prefixes of `text` that match, ascending.
pub fn prefix_matches(p: &[PatChar], text: &str) -> Vec<usize> {
    let toks = compile(p);
    let chars: Vec<char> = text.chars().collect();
    (0..=chars.len()).filter(|&n| match_toks(&toks, &chars[..n])).collect()
}

/// Start offsets (in chars) of suffixes of `text` that match, ascending.
pub fn suffix_matches(p: &[PatChar], text: &str) -> Vec<usize> {
    let toks = compile(p);
    let chars: Vec<char> = text.chars().collect();
    (0..=chars.len()).filter(|&n| match_toks(&toks, &chars[n..])).collect()
}

/// Longest match starting at `start`, if any: returns end index.
pub fn longest_at(p: &[PatChar], chars: &[char], start: usize) -> Option<usize> {
    let toks = compile(p);
    (start..=chars.len()).rev().find(|&e| match_toks(&toks, &chars[start..e]))
}

// ----- brace expansion -----

/// Expand `{a,b}` and `{1..3}` groups found inside unquoted literal parts.
pub fn brace_expand(word: &Word) -> Vec<Word> {
    for (idx, part) in word.iter().enumerate() {
        if let WordPart::Lit(s) = part {
            if let Some(alts) = expand_one(s) {
                let mut out = Vec::new();
                for a in alts {
                    let mut w: Word = word[..idx].to_vec();
                    w.push(WordPart::Lit(a));
                    w.extend(word[idx + 1..].iter().cloned());
                    out.extend(brace_expand(&w));
                }
                return out;
            }
        }
    }
    vec![word.clone()]
}

/// Expand the first brace group in `s` (one level), or None.
fn expand_one(s: &str) -> Option<Vec<String>> {
    let c: Vec<char> = s.chars().collect();
    for open in 0..c.len() {
        if c[open] != '{' || (open > 0 && c[open - 1] == '$') {
            continue;
        }
        let mut depth = 0;
        let mut commas = Vec::new();
        let mut close = None;
        for (j, &ch) in c.iter().enumerate().skip(open) {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(j);
                        break;
                    }
                }
                ',' if depth == 1 => commas.push(j),
                _ => {}
            }
        }
        let close = match close {
            Some(c) => c,
            None => continue,
        };
        let pre: String = c[..open].iter().collect();
        let post: String = c[close + 1..].iter().collect();
        let inner: String = c[open + 1..close].iter().collect();
        if !commas.is_empty() {
            let mut alts = Vec::new();
            let mut last = open + 1;
            for &k in commas.iter().chain(std::iter::once(&close)) {
                let piece: String = c[last..k].iter().collect();
                alts.push(format!("{}{}{}", pre, piece, post));
                last = k + 1;
            }
            return Some(alts);
        }
        if let Some(seq) = range(&inner) {
            return Some(seq.into_iter().map(|x| format!("{}{}{}", pre, x, post)).collect());
        }
    }
    None
}

fn range(inner: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = inner.split("..").collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let step: i64 = if parts.len() == 3 { parts[2].parse().ok()? } else { 1 };
    let step = step.unsigned_abs().max(1) as i64;
    if let (Ok(a), Ok(b)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
        let width = if (parts[0].starts_with('0') && parts[0].len() > 1) || (parts[1].starts_with('0') && parts[1].len() > 1) {
            parts[0].len().max(parts[1].len())
        } else {
            0
        };
        let count = ((a - b).abs() / step + 1) as usize;
        if count > 100_000 {
            return None;
        }
        let dir = if a <= b { step } else { -step };
        return Some((0..count).map(|k| format!("{:0w$}", a + dir * k as i64, w = width)).collect());
    }
    let (a, b) = (parts[0].chars().collect::<Vec<_>>(), parts[1].chars().collect::<Vec<_>>());
    if a.len() == 1 && b.len() == 1 && a[0].is_ascii_alphabetic() && b[0].is_ascii_alphabetic() {
        let (x, y) = (a[0] as i64, b[0] as i64);
        let dir = if x <= y { step } else { -step };
        let count = ((x - y).abs() / step + 1) as usize;
        return Some((0..count).filter_map(|k| char::from_u32((x + dir * k as i64) as u32)).map(|c| c.to_string()).collect());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(matches(&active("*.rs"), "main.rs"));
        assert!(!matches(&active("*.rs"), "main.rsx"));
        assert!(matches(&active("a?c"), "abc"));
        assert!(matches(&active("[a-c]x"), "bx"));
        assert!(matches(&active("[!a-c]x"), "dx"));
        assert!(matches(&active("[[:digit:]]*"), "9lives"));
        assert!(matches(&active("*"), ""));
        let mut p = active("a");
        p.push(('*', false));
        assert!(matches(&p, "a*"));
        assert!(!matches(&p, "ab"));
        assert_eq!(prefix_matches(&active("*/"), "a/b/c"), vec![2, 4]);
    }

    #[test]
    fn braces() {
        let w = vec![WordPart::Lit("a/{b,c}/{1..3}".into())];
        let out: Vec<String> = brace_expand(&w).iter().map(crate::parser::literal_text).collect();
        assert_eq!(out, vec!["a/b/1", "a/b/2", "a/b/3", "a/c/1", "a/c/2", "a/c/3"]);
        assert_eq!(expand_one("{01..03}").unwrap(), vec!["01", "02", "03"]);
        assert_eq!(expand_one("{a..c}").unwrap(), vec!["a", "b", "c"]);
        assert!(expand_one("{}").is_none());
        assert!(expand_one("{a}").is_none());
        assert_eq!(expand_one("x{a,{b,c}}").unwrap(), vec!["xa", "x{b,c}"]);
    }
}
