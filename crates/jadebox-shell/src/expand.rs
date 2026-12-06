//! Word expansion: parameters, command substitution, arithmetic, field
//! splitting, globbing and quote removal.

use crate::ast::*;
use crate::glob::{self, PatChar};
use crate::interp::{Ctl, Shell};
use crate::io::Io;
use jadebox_vfs::Vfs;
use std::io::Write;

enum Piece {
    Seg { text: String, quoted: bool, split: bool },
    Break,
}

enum PVal {
    Str(String),
    List(Vec<String>, bool),
}

#[derive(Default)]
struct Field {
    chars: Vec<PatChar>,
    has_quoted: bool,
}

impl Shell {
    /// Expand a word into zero or more fields (command arguments).
    pub(crate) fn expand_fields(&mut self, w: &Word, io: &Io) -> Result<Vec<String>, Ctl> {
        let mut out = Vec::new();
        for bw in glob::brace_expand(w) {
            let pieces = self.pieces(&bw, false, io)?;
            for f in self.split(pieces) {
                if !self.opts.noglob && glob::has_wildcard(&f.chars) {
                    let m = self.glob_paths(&f.chars);
                    if !m.is_empty() {
                        out.extend(m);
                        continue;
                    }
                }
                out.push(f.chars.iter().map(|c| c.0).collect());
            }
        }
        Ok(out)
    }

    /// Expand a word into a single string (no splitting or globbing).
    pub(crate) fn expand_string(&mut self, w: &Word, io: &Io) -> Result<String, Ctl> {
        let mut s = String::new();
        for p in self.pieces(w, false, io)? {
            match p {
                Piece::Seg { text, .. } => s.push_str(&text),
                Piece::Break => s.push(' '),
            }
        }
        Ok(s)
    }

    /// Expand a word into a glob pattern (quoted characters are literal).
    pub(crate) fn expand_pattern(&mut self, w: &Word, io: &Io) -> Result<Vec<PatChar>, Ctl> {
        let mut out = Vec::new();
        for p in self.pieces(w, false, io)? {
            match p {
                Piece::Seg { text, quoted, .. } => out.extend(text.chars().map(|c| (c, !quoted))),
                Piece::Break => out.push((' ', false)),
            }
        }
        Ok(out)
    }

    /// Expand the right side of `=~`: quoted parts match literally.
    pub(crate) fn expand_regex(&mut self, w: &Word, io: &Io) -> Result<String, Ctl> {
        let mut out = String::new();
        for p in self.pieces(w, false, io)? {
            match p {
                Piece::Seg { text, quoted: true, .. } => out.push_str(&regex_lite::escape(&text)),
                Piece::Seg { text, .. } => out.push_str(&text),
                Piece::Break => out.push(' '),
            }
        }
        Ok(out)
    }

    fn pieces(&mut self, w: &Word, in_dq: bool, io: &Io) -> Result<Vec<Piece>, Ctl> {
        let mut out = Vec::new();
        for part in w {
            match part {
                WordPart::Lit(t) => out.push(Piece::Seg { text: t.clone(), quoted: in_dq, split: false }),
                WordPart::QLit(t) => out.push(Piece::Seg { text: t.clone(), quoted: true, split: false }),
                WordPart::Tilde => {
                    let home = self.get_var("HOME").unwrap_or_else(|| "~".into());
                    out.push(Piece::Seg { text: home, quoted: true, split: false });
                }
                WordPart::DQuoted(ps) => {
                    let only_at = matches!(ps.as_slice(), [WordPart::Param(ParamExp { name, op: ParamOp::Plain })] if name == "@");
                    let inner = self.pieces(ps, true, io)?;
                    if inner.is_empty() {
                        if !(only_at && self.positional.is_empty()) {
                            out.push(Piece::Seg { text: String::new(), quoted: true, split: false });
                        }
                    } else {
                        out.extend(inner);
                    }
                }
                WordPart::Param(p) => match self.param(p, in_dq, io)? {
                    PVal::Str(s) => out.push(Piece::Seg { text: s, quoted: in_dq, split: !in_dq }),
                    PVal::List(items, star) => {
                        if in_dq && !star {
                            for (i, it) in items.into_iter().enumerate() {
                                if i > 0 {
                                    out.push(Piece::Break);
                                }
                                out.push(Piece::Seg { text: it, quoted: true, split: false });
                            }
                        } else {
                            let sep = if in_dq { self.get_var("IFS").and_then(|s| s.chars().next()).map(|c| c.to_string()).unwrap_or_default() } else { " ".into() };
                            out.push(Piece::Seg { text: items.join(&sep), quoted: in_dq, split: !in_dq });
                        }
                    }
                },
                WordPart::CmdSub(s) => {
                    let text = self.capture(s, io)?;
                    out.push(Piece::Seg { text, quoted: in_dq, split: !in_dq });
                }
                WordPart::Arith(e) => {
                    let v = self.arith(e, io)?;
                    out.push(Piece::Seg { text: v.to_string(), quoted: in_dq, split: !in_dq });
                }
            }
        }
        Ok(out)
    }

    fn split(&self, pieces: Vec<Piece>) -> Vec<Field> {
        let ifs = self.get_var("IFS").unwrap_or_else(|| " \t\n".into());
        let mut fields = Vec::new();
        let mut cur = Field::default();
        for p in pieces {
            match p {
                Piece::Break => fields.push(std::mem::take(&mut cur)),
                Piece::Seg { text, quoted: true, .. } => {
                    cur.chars.extend(text.chars().map(|c| (c, false)));
                    cur.has_quoted = true;
                }
                Piece::Seg { text, split: false, .. } => cur.chars.extend(text.chars().map(|c| (c, true))),
                Piece::Seg { text, .. } => {
                    for ch in text.chars() {
                        if ifs.contains(ch) {
                            if ch.is_whitespace() {
                                if !cur.chars.is_empty() || cur.has_quoted {
                                    fields.push(std::mem::take(&mut cur));
                                }
                            } else {
                                fields.push(std::mem::take(&mut cur));
                            }
                        } else {
                            cur.chars.push((ch, true));
                        }
                    }
                }
            }
        }
        if !cur.chars.is_empty() || cur.has_quoted {
            fields.push(cur);
        }
        fields
    }

    fn glob_paths(&self, pat: &[PatChar]) -> Vec<String> {
        let absolute = pat.first().map(|c| c.0 == '/').unwrap_or(false);
        let dir_only = pat.last().map(|c| c.0 == '/').unwrap_or(false);
        let comps: Vec<&[PatChar]> = pat.split(|c| c.0 == '/').filter(|c| !c.is_empty()).collect();
        let mut paths: Vec<String> = vec![if absolute { "/".into() } else { String::new() }];
        let join = |base: &str, name: &str| -> String {
            if base.is_empty() {
                name.to_string()
            } else if base.ends_with('/') {
                format!("{}{}", base, name)
            } else {
                format!("{}/{}", base, name)
            }
        };
        let fs = self.rt.fs.clone();
        for (i, comp) in comps.iter().enumerate() {
            let last = i == comps.len() - 1;
            let mut next = Vec::new();
            if glob::has_wildcard(comp) {
                let dot_ok = comp.first().map(|c| c.0 == '.').unwrap_or(false);
                for base in &paths {
                    let dir = match jadebox_vfs::path::resolve(&self.cwd, if base.is_empty() { "." } else { base }) {
                        Ok(d) => d,
                        Err(_) => continue,
                    };
                    if let Ok(entries) = fs.list_dir(&dir) {
                        for e in entries {
                            if e.name.starts_with('.') && !dot_ok {
                                continue;
                            }
                            if (!last || dir_only) && !e.metadata.is_dir() {
                                continue;
                            }
                            if glob::matches(comp, &e.name) {
                                next.push(join(base, &e.name));
                            }
                        }
                    }
                }
            } else {
                let name: String = comp.iter().map(|c| c.0).collect();
                for base in &paths {
                    let p = join(base, &name);
                    let ok = jadebox_vfs::path::resolve(&self.cwd, &p).ok().and_then(|a| fs.stat(&a).ok()).is_some();
                    if ok {
                        next.push(p);
                    }
                }
            }
            paths = next;
            if paths.is_empty() {
                break;
            }
        }
        if dir_only {
            for p in paths.iter_mut() {
                p.push('/');
            }
        }
        paths.sort();
        paths
    }

    fn param(&mut self, p: &ParamExp, in_dq: bool, io: &Io) -> Result<PVal, Ctl> {
        let name = p.name.as_str();
        if name == "@" || name == "*" {
            match &p.op {
                ParamOp::Plain => return Ok(PVal::List(self.positional.clone(), name == "*")),
                ParamOp::Length => return Ok(PVal::Str(self.positional.len().to_string())),
                _ => {}
            }
        }
        let val = if name == "RANDOM" { Some((self.next_random() % 32768).to_string()) } else { self.get_var(name) };
        let missing = |colon: bool, v: &Option<String>| v.is_none() || (colon && v.as_deref() == Some(""));
        let special = name.len() == 1 && !name.chars().next().unwrap().is_ascii_alphabetic() || name == "RANDOM";
        let operand = |sh: &mut Shell, w: &Word| -> Result<String, Ctl> {
            if in_dq {
                sh.expand_string(&vec![WordPart::DQuoted(w.clone())], io)
            } else {
                sh.expand_string(w, io)
            }
        };
        Ok(PVal::Str(match &p.op {
            ParamOp::Plain => {
                if val.is_none() && self.opts.nounset && !special {
                    let _ = writeln!(&io.stderr, "jadebox: {}: unbound variable", name);
                    return Err(Ctl::Exit(1));
                }
                val.unwrap_or_default()
            }
            ParamOp::Length => val.unwrap_or_default().chars().count().to_string(),
            ParamOp::Default { colon, word } => {
                if missing(*colon, &val) {
                    operand(self, word)?
                } else {
                    val.unwrap()
                }
            }
            ParamOp::Assign { colon, word } => {
                if missing(*colon, &val) {
                    let v = operand(self, word)?;
                    if let Err(m) = self.set_var(name, &v) {
                        let _ = writeln!(&io.stderr, "jadebox: {}", m);
                        return Err(Ctl::Failed(1));
                    }
                    v
                } else {
                    val.unwrap()
                }
            }
            ParamOp::Error { colon, word } => {
                if missing(*colon, &val) {
                    let msg = operand(self, word)?;
                    let msg = if msg.is_empty() { "parameter null or not set".to_string() } else { msg };
                    let _ = writeln!(&io.stderr, "jadebox: {}: {}", name, msg);
                    return Err(Ctl::Exit(1));
                }
                val.unwrap()
            }
            ParamOp::Alt { colon, word } => {
                if missing(*colon, &val) {
                    String::new()
                } else {
                    operand(self, word)?
                }
            }
            ParamOp::TrimPrefix { longest, pattern } => {
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(pattern, io)?;
                let lens = glob::prefix_matches(&pat, &v);
                let n = if *longest { lens.last() } else { lens.first() };
                match n {
                    Some(&n) => v.chars().skip(n).collect(),
                    None => v,
                }
            }
            ParamOp::TrimSuffix { longest, pattern } => {
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(pattern, io)?;
                let starts = glob::suffix_matches(&pat, &v);
                let n = if *longest { starts.first() } else { starts.last() };
                match n {
                    Some(&n) => v.chars().take(n).collect(),
                    None => v,
                }
            }
            ParamOp::Replace { all, anchor, pattern, with } => {
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(pattern, io)?;
                let rep = operand(self, with)?;
                if pat.is_empty() {
                    v
                } else {
                    let chars: Vec<char> = v.chars().collect();
                    match anchor {
                        Anchor::Start => match glob::prefix_matches(&pat, &v).last() {
                            Some(&n) => format!("{}{}", rep, chars[n..].iter().collect::<String>()),
                            None => v,
                        },
                        Anchor::End => match glob::suffix_matches(&pat, &v).first() {
                            Some(&n) => format!("{}{}", chars[..n].iter().collect::<String>(), rep),
                            None => v,
                        },
                        Anchor::None => {
                            let mut out = String::new();
                            let mut i = 0;
                            let mut done = false;
                            while i < chars.len() {
                                if !done {
                                    if let Some(end) = glob::longest_at(&pat, &chars, i).filter(|&e| e > i) {
                                        out.push_str(&rep);
                                        i = end;
                                        if !*all {
                                            done = true;
                                        }
                                        continue;
                                    }
                                }
                                out.push(chars[i]);
                                i += 1;
                            }
                            out
                        }
                    }
                }
            }
            ParamOp::Substring { offset, length } => {
                let v = val.unwrap_or_default();
                let chars: Vec<char> = v.chars().collect();
                let len = chars.len() as i64;
                let mut off = self.arith(offset, io)?;
                if off < 0 {
                    off = (len + off).max(0);
                }
                if off > len {
                    String::new()
                } else {
                    let end = match length {
                        None => len,
                        Some(l) => {
                            let l = self.arith(l, io)?;
                            if l < 0 {
                                len + l
                            } else {
                                (off + l).min(len)
                            }
                        }
                    };
                    if end < off {
                        String::new()
                    } else {
                        chars[off as usize..end as usize].iter().collect()
                    }
                }
            }
            ParamOp::Case { upper, all } => {
                let v = val.unwrap_or_default();
                let conv = |s: &str| if *upper { s.to_uppercase() } else { s.to_lowercase() };
                if *all {
                    conv(&v)
                } else {
                    let mut c = v.chars();
                    match c.next() {
                        Some(f) => format!("{}{}", conv(&f.to_string()), c.as_str()),
                        None => v,
                    }
                }
            }
        }))
    }
}
