//! Recursive-descent parser for the JadeBox shell language (a practical
//! POSIX sh / Bash subset). Parsing completes before anything runs, so a
//! syntax error never leaves half-applied side effects.

use crate::ast::*;
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct ParseError {
    pub message: String,
    pub line: usize,
    /// True when more input could complete the script (unclosed quote, missing `fi`...).
    pub incomplete: bool,
}

type PResult<T> = Result<T, ParseError>;

struct PendingDoc {
    delim: String,
    strip: bool,
    quoted: bool,
    slot: Arc<OnceLock<Word>>,
}

pub struct Parser {
    c: Vec<char>,
    i: usize,
    pending: Vec<PendingDoc>,
}

/// Parse a complete script.
pub fn parse(src: &str) -> PResult<Script> {
    let mut p = Parser { c: src.chars().collect(), i: 0, pending: Vec::new() };
    let script = p.parse_list(&[])?;
    p.skip_blanks();
    if let Some(c) = p.peek() {
        let tok = if c == ')' { ")".to_string() } else { p.peek_word_text() };
        return Err(p.err(&format!("syntax error near unexpected token `{}`", tok)));
    }
    if !p.pending.is_empty() {
        p.read_heredocs();
    }
    Ok(script)
}

fn is_meta(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>')
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

const UNEXPECTED: &[&str] = &["then", "else", "elif", "fi", "do", "done", "esac", "}", "]]"];

impl Parser {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }
    fn peek_at(&self, n: usize) -> Option<char> {
        self.c.get(self.i + n).copied()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        self.i += 1;
        c
    }
    fn starts_with(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(k, ch)| self.peek_at(k) == Some(ch))
    }
    fn line(&self) -> usize {
        self.c[..self.i.min(self.c.len())].iter().filter(|&&c| c == '\n').count() + 1
    }
    fn err(&self, msg: &str) -> ParseError {
        ParseError { message: msg.to_string(), line: self.line(), incomplete: false }
    }
    fn eof_err(&self, msg: &str) -> ParseError {
        ParseError { message: msg.to_string(), line: self.line(), incomplete: true }
    }

    /// Skip spaces, tabs, line continuations and comments (not newlines).
    fn skip_blanks(&mut self) {
        loop {
            match self.peek() {
                Some(' ') | Some('\t') | Some('\r') => self.i += 1,
                Some('\\') if self.peek_at(1) == Some('\n') => self.i += 2,
                Some('#') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
    }

    /// Consume one newline and read any here-document bodies queued on that line.
    fn newline(&mut self) {
        if self.peek() == Some('\n') {
            self.i += 1;
        }
        if !self.pending.is_empty() {
            self.read_heredocs();
        }
    }

    fn linebreak(&mut self) {
        loop {
            self.skip_blanks();
            if self.peek() == Some('\n') {
                self.newline();
            } else {
                break;
            }
        }
    }

    fn read_heredocs(&mut self) {
        let docs: Vec<PendingDoc> = self.pending.drain(..).collect();
        for d in docs {
            let mut body = String::new();
            loop {
                if self.peek().is_none() {
                    break;
                }
                let mut line = String::new();
                while let Some(c) = self.peek() {
                    self.i += 1;
                    if c == '\n' {
                        break;
                    }
                    line.push(c);
                }
                let check = if d.strip { line.trim_start_matches('\t') } else { line.as_str() };
                if check == d.delim {
                    break;
                }
                body.push_str(check);
                body.push('\n');
            }
            let word = if d.quoted { vec![WordPart::QLit(body)] } else { vec![WordPart::DQuoted(parse_heredoc_body(&body))] };
            let _ = d.slot.set(word);
        }
    }

    /// The raw text of the next token (without consuming it), for keyword checks.
    fn peek_word_text(&self) -> String {
        let mut j = self.i;
        let mut s = String::new();
        while let Some(&c) = self.c.get(j) {
            if is_meta(c) {
                break;
            }
            s.push(c);
            j += 1;
        }
        if s.is_empty() {
            if let Some(&c) = self.c.get(self.i) {
                s.push(c);
            }
        }
        s
    }

    fn at_keyword(&mut self, kw: &str) -> bool {
        self.skip_blanks();
        self.peek_word_text() == kw
    }

    fn expect_keyword(&mut self, kw: &str) -> PResult<()> {
        self.linebreak();
        if self.at_keyword(kw) {
            self.i += kw.chars().count();
            Ok(())
        } else if self.peek().is_none() {
            Err(self.eof_err(&format!("syntax error: expected `{}` before end of input", kw)))
        } else {
            Err(self.err(&format!("syntax error: expected `{}`, found `{}`", kw, self.peek_word_text())))
        }
    }

    fn at_list_end(&mut self, stop: &[&str]) -> bool {
        self.skip_blanks();
        match self.peek() {
            None | Some(')') => true,
            Some(';') if matches!(self.peek_at(1), Some(';') | Some('&')) => true,
            _ => {
                let w = self.peek_word_text();
                stop.contains(&w.as_str())
            }
        }
    }

    fn parse_list(&mut self, stop: &[&str]) -> PResult<Script> {
        let mut items = Vec::new();
        loop {
            self.linebreak();
            if self.at_list_end(stop) {
                break;
            }
            let and_or = self.parse_and_or()?;
            self.skip_blanks();
            let mut background = false;
            if self.peek() == Some('&') && !matches!(self.peek_at(1), Some('&') | Some('>')) {
                self.i += 1;
                background = true;
            }
            items.push(ListItem { and_or, background });
            self.skip_blanks();
            match self.peek() {
                Some(';') if !matches!(self.peek_at(1), Some(';') | Some('&')) => self.i += 1,
                Some('\n') => self.newline(),
                _ if background => {}
                _ => {
                    if !self.at_list_end(stop) {
                        let tok = self.peek_word_text();
                        return Err(self.err(&format!("syntax error near unexpected token `{}`", tok)));
                    }
                }
            }
        }
        Ok(items)
    }

    fn parse_and_or(&mut self) -> PResult<AndOr> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();
        loop {
            self.skip_blanks();
            let conn = if self.starts_with("&&") {
                Connector::And
            } else if self.starts_with("||") {
                Connector::Or
            } else {
                break;
            };
            self.i += 2;
            self.linebreak();
            rest.push((conn, self.parse_pipeline()?));
        }
        Ok(AndOr { first, rest })
    }

    fn parse_pipeline(&mut self) -> PResult<Pipeline> {
        self.skip_blanks();
        let mut negate = false;
        if self.peek() == Some('!') && matches!(self.peek_at(1), Some(' ') | Some('\t')) {
            self.i += 1;
            negate = true;
        }
        let mut cmds = vec![self.parse_command()?];
        loop {
            self.skip_blanks();
            if self.peek() == Some('|') && self.peek_at(1) != Some('|') {
                self.i += 1;
                let both = self.peek() == Some('&');
                if both {
                    // `a |& b` == `a 2>&1 | b`
                    self.i += 1;
                    let dup = Redirect { fd: Some(2), op: RedirOp::DupOut, target: RedirTarget::Word(vec![WordPart::Lit("1".into())]) };
                    match cmds.last_mut().unwrap() {
                        Cmd::Simple(s) => s.redirects.push(dup),
                        Cmd::Compound(_, r) => r.push(dup),
                        Cmd::FuncDef(..) => {}
                    }
                }
                self.linebreak();
                cmds.push(self.parse_command()?);
            } else {
                break;
            }
        }
        Ok(Pipeline { negate, cmds })
    }

    fn parse_command(&mut self) -> PResult<Cmd> {
        self.skip_blanks();
        let compound = match self.peek() {
            None => return Err(self.eof_err("syntax error: unexpected end of input")),
            Some('(') if self.peek_at(1) == Some('(') => {
                self.i += 2;
                Some(Compound::Arith(self.read_arith_raw()?))
            }
            Some('(') => {
                self.i += 1;
                let body = self.parse_list(&[])?;
                self.skip_blanks();
                if self.bump() != Some(')') {
                    return Err(self.eof_err("syntax error: expected `)`"));
                }
                Some(Compound::Subshell(body))
            }
            _ => {
                let w = self.peek_word_text();
                match w.as_str() {
                    "if" => Some(self.parse_if()?),
                    "while" | "until" => Some(self.parse_while(w == "until")?),
                    "for" => Some(self.parse_for()?),
                    "case" => Some(self.parse_case()?),
                    "{" => {
                        self.i += 1;
                        let body = self.parse_list(&["}"])?;
                        self.expect_keyword("}")?;
                        Some(Compound::Brace(body))
                    }
                    "[[" => {
                        self.i += 2;
                        let e = self.parse_cond_or()?;
                        self.skip_cond_blanks();
                        if !self.starts_with("]]") {
                            return Err(self.err("syntax error: expected `]]`"));
                        }
                        self.i += 2;
                        Some(Compound::Cond(e))
                    }
                    "function" => {
                        self.i += "function".len();
                        self.skip_blanks();
                        let name = self.read_name();
                        if name.is_empty() {
                            return Err(self.err("syntax error: expected function name"));
                        }
                        self.skip_blanks();
                        if self.starts_with("()") {
                            self.i += 2;
                        } else if self.peek() == Some('(') {
                            self.i += 1;
                            self.skip_blanks();
                            if self.bump() != Some(')') {
                                return Err(self.err("syntax error: expected `)`"));
                            }
                        }
                        self.linebreak();
                        let body = self.parse_command()?;
                        return Ok(Cmd::FuncDef(name, Arc::new(body)));
                    }
                    w if UNEXPECTED.contains(&w) => {
                        return Err(self.err(&format!("syntax error near unexpected token `{}`", w)));
                    }
                    _ => None,
                }
            }
        };
        match compound {
            Some(c) => {
                let mut redirects = Vec::new();
                loop {
                    self.skip_blanks();
                    if self.is_redirect_start() {
                        redirects.push(self.parse_redirect()?);
                    } else {
                        break;
                    }
                }
                Ok(Cmd::Compound(c, redirects))
            }
            None => self.parse_simple(),
        }
    }

    fn read_name(&mut self) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if is_meta(c) || c == '(' {
                break;
            }
            s.push(c);
            self.i += 1;
        }
        s
    }

    fn read_arith_raw(&mut self) -> PResult<String> {
        let mut depth = 0i32;
        let mut s = String::new();
        loop {
            match self.bump() {
                None => return Err(self.eof_err("syntax error: unterminated arithmetic `((`")),
                Some('(') => {
                    depth += 1;
                    s.push('(');
                }
                Some(')') if depth == 0 => {
                    if self.peek() == Some(')') {
                        self.i += 1;
                        return Ok(s);
                    }
                    return Err(self.err("syntax error: expected `))`"));
                }
                Some(')') => {
                    depth -= 1;
                    s.push(')');
                }
                Some(c) => s.push(c),
            }
        }
    }

    fn parse_if(&mut self) -> PResult<Compound> {
        self.i += 2;
        let mut branches = Vec::new();
        let mut else_ = None;
        let cond = self.parse_list(&["then"])?;
        self.expect_keyword("then")?;
        let body = self.parse_list(&["elif", "else", "fi"])?;
        branches.push((cond, body));
        loop {
            self.linebreak();
            if self.at_keyword("elif") {
                self.i += 4;
                let cond = self.parse_list(&["then"])?;
                self.expect_keyword("then")?;
                let body = self.parse_list(&["elif", "else", "fi"])?;
                branches.push((cond, body));
            } else if self.at_keyword("else") {
                self.i += 4;
                else_ = Some(self.parse_list(&["fi"])?);
                self.expect_keyword("fi")?;
                break;
            } else {
                self.expect_keyword("fi")?;
                break;
            }
        }
        Ok(Compound::If { branches, else_ })
    }

    fn parse_while(&mut self, until: bool) -> PResult<Compound> {
        self.i += if until { 5 } else { 5 };
        let cond = self.parse_list(&["do"])?;
        self.expect_keyword("do")?;
        let body = self.parse_list(&["done"])?;
        self.expect_keyword("done")?;
        Ok(Compound::While { cond, body, until })
    }

    fn parse_do_done(&mut self) -> PResult<Script> {
        self.linebreak();
        if self.peek() == Some(';') {
            self.i += 1;
        }
        self.linebreak();
        if self.at_keyword("{") {
            self.i += 1;
            let body = self.parse_list(&["}"])?;
            self.expect_keyword("}")?;
            return Ok(body);
        }
        self.expect_keyword("do")?;
        let body = self.parse_list(&["done"])?;
        self.expect_keyword("done")?;
        Ok(body)
    }

    fn parse_for(&mut self) -> PResult<Compound> {
        self.i += 3;
        self.skip_blanks();
        if self.starts_with("((") {
            self.i += 2;
            let raw = self.read_arith_raw()?;
            let parts: Vec<&str> = raw.splitn(3, ';').collect();
            if parts.len() != 3 {
                return Err(self.err("syntax error: expected `for ((init; cond; step))`"));
            }
            let body = self.parse_do_done()?;
            return Ok(Compound::ForArith {
                init: parts[0].trim().into(),
                cond: parts[1].trim().into(),
                step: parts[2].trim().into(),
                body,
            });
        }
        let var = self.read_name();
        if var.is_empty() || !var.chars().next().map(is_name_start).unwrap_or(false) || !var.chars().all(is_name_char) {
            return Err(self.err(&format!("syntax error: invalid for-loop variable `{}`", var)));
        }
        self.linebreak();
        let mut items = None;
        if self.at_keyword("in") {
            self.i += 2;
            let mut ws = Vec::new();
            loop {
                self.skip_blanks();
                match self.peek() {
                    None | Some(';') | Some('\n') => break,
                    _ => ws.push(self.parse_word()?),
                }
            }
            items = Some(ws);
        }
        let body = self.parse_do_done()?;
        Ok(Compound::For { var, items, body })
    }

    fn parse_case(&mut self) -> PResult<Compound> {
        self.i += 4;
        self.skip_blanks();
        let word = self.parse_word()?;
        self.expect_keyword("in")?;
        let mut arms = Vec::new();
        loop {
            self.linebreak();
            if self.at_keyword("esac") {
                self.i += 4;
                break;
            }
            if self.peek().is_none() {
                return Err(self.eof_err("syntax error: expected `esac`"));
            }
            if self.peek() == Some('(') {
                self.i += 1;
            }
            let mut patterns = Vec::new();
            loop {
                self.skip_blanks();
                patterns.push(self.parse_word()?);
                self.skip_blanks();
                match self.bump() {
                    Some('|') => continue,
                    Some(')') => break,
                    None => return Err(self.eof_err("syntax error in case pattern")),
                    Some(c) => return Err(self.err(&format!("syntax error in case pattern near `{}`", c))),
                }
            }
            let body = self.parse_list(&["esac"])?;
            self.skip_blanks();
            let mut fallthrough = false;
            if self.starts_with(";;&") {
                self.i += 3;
            } else if self.starts_with(";;") {
                self.i += 2;
            } else if self.starts_with(";&") {
                self.i += 2;
                fallthrough = true;
            }
            arms.push(CaseArm { patterns, body, fallthrough });
        }
        Ok(Compound::Case { word, arms })
    }

    // ----- [[ ... ]] -----

    fn skip_cond_blanks(&mut self) {
        loop {
            self.skip_blanks();
            if self.peek() == Some('\n') {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn parse_cond_or(&mut self) -> PResult<CondExpr> {
        let mut l = self.parse_cond_and()?;
        loop {
            self.skip_cond_blanks();
            if self.starts_with("||") {
                self.i += 2;
                let r = self.parse_cond_and()?;
                l = CondExpr::Or(Box::new(l), Box::new(r));
            } else {
                return Ok(l);
            }
        }
    }

    fn parse_cond_and(&mut self) -> PResult<CondExpr> {
        let mut l = self.parse_cond_not()?;
        loop {
            self.skip_cond_blanks();
            if self.starts_with("&&") {
                self.i += 2;
                let r = self.parse_cond_not()?;
                l = CondExpr::And(Box::new(l), Box::new(r));
            } else {
                return Ok(l);
            }
        }
    }

    fn parse_cond_not(&mut self) -> PResult<CondExpr> {
        self.skip_cond_blanks();
        if self.peek() == Some('!') && matches!(self.peek_at(1), Some(' ') | Some('\t')) {
            self.i += 1;
            return Ok(CondExpr::Not(Box::new(self.parse_cond_not()?)));
        }
        if self.peek() == Some('(') {
            self.i += 1;
            let e = self.parse_cond_or()?;
            self.skip_cond_blanks();
            if self.bump() != Some(')') {
                return Err(self.err("syntax error in conditional: expected `)`"));
            }
            return Ok(e);
        }
        self.parse_cond_primary()
    }

    fn cond_word(&mut self) -> PResult<Word> {
        self.skip_cond_blanks();
        if self.starts_with("]]") || self.peek().is_none() {
            return Err(self.err("syntax error in conditional: expected operand"));
        }
        self.parse_word()
    }

    fn parse_cond_primary(&mut self) -> PResult<CondExpr> {
        self.skip_cond_blanks();
        let t = self.peek_word_text();
        const UNARY: &[&str] = &[
            "-e", "-f", "-d", "-s", "-r", "-w", "-x", "-z", "-n", "-L", "-h", "-a", "-v", "-p", "-S", "-b", "-c", "-g", "-u", "-k", "-O", "-G", "-N", "-t",
        ];
        if UNARY.contains(&t.as_str()) {
            let save = self.i;
            self.i += t.len();
            self.skip_cond_blanks();
            let next = self.peek_word_text();
            if !self.starts_with("]]") && !self.starts_with("&&") && !self.starts_with("||") && !is_cond_binop(&next) {
                let w = self.cond_word()?;
                return Ok(CondExpr::Unary(t, w));
            }
            self.i = save;
        }
        let left = self.cond_word()?;
        self.skip_blanks();
        let op = if self.peek() == Some('<') || self.peek() == Some('>') {
            let c = self.bump().unwrap();
            c.to_string()
        } else {
            let t = self.peek_word_text();
            if is_cond_binop(&t) {
                self.i += t.len();
                t
            } else {
                return Ok(CondExpr::Word(left));
            }
        };
        let right = if op == "=~" { self.regex_word()? } else { self.cond_word()? };
        Ok(CondExpr::Binary(left, op, right))
    }

    /// Right-hand side of `=~`: parentheses and `|` are part of the regex.
    fn regex_word(&mut self) -> PResult<Word> {
        self.skip_blanks();
        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut depth = 0;
        while let Some(c) = self.peek() {
            if depth == 0 && (c == ' ' || c == '\t' || c == '\n' || self.starts_with("]]") || self.starts_with("&&") || self.starts_with("||")) {
                break;
            }
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            match c {
                '\'' | '"' | '$' | '\\' => {
                    if !lit.is_empty() {
                        parts.push(WordPart::Lit(std::mem::take(&mut lit)));
                    }
                    let mut w = self.word_until(&|ch| is_meta(ch) || ch == '(' || ch == ')', false, true)?;
                    parts.append(&mut w);
                }
                _ => {
                    lit.push(c);
                    self.i += 1;
                }
            }
        }
        if !lit.is_empty() {
            parts.push(WordPart::Lit(lit));
        }
        Ok(parts)
    }

    // ----- simple commands, redirections, words -----

    fn is_redirect_start(&self) -> bool {
        let mut j = self.i;
        while let Some(c) = self.c.get(j) {
            if c.is_ascii_digit() {
                j += 1;
            } else {
                break;
            }
        }
        match self.c.get(j) {
            Some('<') | Some('>') => true,
            Some('&') if j == self.i => self.c.get(j + 1) == Some(&'>'),
            _ => false,
        }
    }

    fn parse_redirect(&mut self) -> PResult<Redirect> {
        let mut digits = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                digits.push(c);
                self.i += 1;
            } else {
                break;
            }
        }
        let fd = if digits.is_empty() { None } else { Some(digits.parse::<u32>().map_err(|_| self.err("bad file descriptor"))?) };
        let ops: &[(&str, RedirOp)] = &[
            ("&>>", RedirOp::AppendErr),
            ("&>", RedirOp::OutErr),
            ("<<<", RedirOp::HereStr),
            ("<<-", RedirOp::HereDoc),
            ("<<", RedirOp::HereDoc),
            ("<&", RedirOp::DupIn),
            ("<>", RedirOp::ReadWrite),
            ("<", RedirOp::In),
            (">>", RedirOp::Append),
            (">&", RedirOp::DupOut),
            (">|", RedirOp::Out),
            (">", RedirOp::Out),
        ];
        let (text, op) = ops.iter().find(|(t, _)| self.starts_with(t)).copied().ok_or_else(|| self.err("bad redirection"))?;
        self.i += text.len();
        self.skip_blanks();
        if self.peek().map(is_meta).unwrap_or(true) {
            return Err(self.err(&format!("syntax error: expected word after `{}`", text)));
        }
        let word = self.parse_word()?;
        if op == RedirOp::HereDoc {
            let quoted = word.iter().any(|p| matches!(p, WordPart::QLit(_) | WordPart::DQuoted(_)));
            let delim = literal_text(&word);
            let slot = Arc::new(OnceLock::new());
            self.pending.push(PendingDoc { delim, strip: text == "<<-", quoted, slot: slot.clone() });
            return Ok(Redirect { fd, op, target: RedirTarget::HereDoc(slot) });
        }
        Ok(Redirect { fd, op, target: RedirTarget::Word(word) })
    }

    fn parse_simple(&mut self) -> PResult<Cmd> {
        let mut cmd = SimpleCmd::default();
        loop {
            self.skip_blanks();
            if self.is_redirect_start() {
                cmd.redirects.push(self.parse_redirect()?);
                continue;
            }
            match self.peek() {
                None | Some('\n') | Some(';') | Some('&') | Some('|') | Some(')') => break,
                Some('(') => {
                    if cmd.words.len() == 1 && cmd.assigns.is_empty() && cmd.redirects.is_empty() {
                        let name = literal_text(&cmd.words[0]);
                        self.i += 1;
                        self.skip_blanks();
                        if self.bump() != Some(')') {
                            return Err(self.err("syntax error: expected `)` in function definition"));
                        }
                        self.linebreak();
                        let body = self.parse_command()?;
                        return Ok(Cmd::FuncDef(name, Arc::new(body)));
                    }
                    return Err(self.err("syntax error near unexpected token `(`"));
                }
                _ => {}
            }
            let w = self.parse_word()?;
            if cmd.words.is_empty() {
                if let Some(a) = as_assignment(&w) {
                    cmd.assigns.push(a);
                    continue;
                }
            }
            cmd.words.push(w);
        }
        if cmd.words.is_empty() && cmd.assigns.is_empty() && cmd.redirects.is_empty() {
            let tok = self.peek().map(|c| c.to_string()).unwrap_or_else(|| "end of input".into());
            if self.peek().is_none() {
                return Err(self.eof_err("syntax error: unexpected end of input"));
            }
            return Err(self.err(&format!("syntax error near unexpected token `{}`", tok)));
        }
        Ok(Cmd::Simple(cmd))
    }

    fn parse_word(&mut self) -> PResult<Word> {
        self.word_until(&is_meta, true, true)
    }

    /// Read a word until `stop` matches an unquoted character.
    fn word_until(&mut self, stop: &dyn Fn(char) -> bool, tilde: bool, quotes: bool) -> PResult<Word> {
        let mut parts = Vec::new();
        let mut lit = String::new();
        if tilde && self.peek() == Some('~') && self.peek_at(1).map(|c| c == '/' || stop(c)).unwrap_or(true) {
            self.i += 1;
            parts.push(WordPart::Tilde);
        }
        macro_rules! flush {
            () => {
                if !lit.is_empty() {
                    parts.push(WordPart::Lit(std::mem::take(&mut lit)));
                }
            };
        }
        while let Some(c) = self.peek() {
            if stop(c) {
                break;
            }
            match c {
                '\'' if quotes => {
                    flush!();
                    self.i += 1;
                    let mut s = String::new();
                    loop {
                        match self.bump() {
                            None => return Err(self.eof_err("unterminated single quote")),
                            Some('\'') => break,
                            Some(ch) => s.push(ch),
                        }
                    }
                    parts.push(WordPart::QLit(s));
                }
                '"' if quotes => {
                    flush!();
                    self.i += 1;
                    let inner = self.dquoted()?;
                    parts.push(WordPart::DQuoted(inner));
                }
                '\\' => {
                    self.i += 1;
                    match self.peek() {
                        None => lit.push('\\'),
                        Some('\n') => self.i += 1,
                        Some(ch) => {
                            flush!();
                            self.i += 1;
                            parts.push(WordPart::QLit(ch.to_string()));
                        }
                    }
                }
                '$' => {
                    flush!();
                    parts.push(self.dollar()?);
                }
                '`' => {
                    flush!();
                    parts.push(self.backtick()?);
                }
                _ => {
                    lit.push(c);
                    self.i += 1;
                }
            }
        }
        flush!();
        Ok(parts)
    }

    fn dquoted(&mut self) -> PResult<Vec<WordPart>> {
        let mut parts = Vec::new();
        let mut lit = String::new();
        loop {
            match self.peek() {
                None => return Err(self.eof_err("unterminated double quote")),
                Some('"') => {
                    self.i += 1;
                    break;
                }
                Some('\\') => {
                    self.i += 1;
                    match self.peek() {
                        Some(c @ ('$' | '`' | '"' | '\\')) => {
                            lit.push(c);
                            self.i += 1;
                        }
                        Some('\n') => self.i += 1,
                        _ => lit.push('\\'),
                    }
                }
                Some('$') => {
                    if !lit.is_empty() {
                        parts.push(WordPart::Lit(std::mem::take(&mut lit)));
                    }
                    parts.push(self.dollar()?);
                }
                Some('`') => {
                    if !lit.is_empty() {
                        parts.push(WordPart::Lit(std::mem::take(&mut lit)));
                    }
                    parts.push(self.backtick()?);
                }
                Some(c) => {
                    lit.push(c);
                    self.i += 1;
                }
            }
        }
        if !lit.is_empty() {
            parts.push(WordPart::Lit(lit));
        }
        Ok(parts)
    }

    fn backtick(&mut self) -> PResult<WordPart> {
        self.i += 1;
        let mut s = String::new();
        loop {
            match self.bump() {
                None => return Err(self.eof_err("unterminated backquote")),
                Some('`') => break,
                Some('\\') => match self.peek() {
                    Some(c @ ('`' | '\\' | '$')) => {
                        s.push(c);
                        self.i += 1;
                    }
                    _ => s.push('\\'),
                },
                Some(c) => s.push(c),
            }
        }
        let script = parse(&s).map_err(|e| ParseError { line: self.line(), ..e })?;
        Ok(WordPart::CmdSub(Arc::new(script)))
    }

    fn dollar(&mut self) -> PResult<WordPart> {
        match self.peek_at(1) {
            Some('(') if self.peek_at(2) == Some('(') => {
                self.i += 3;
                Ok(WordPart::Arith(self.read_arith_raw()?))
            }
            Some('(') => {
                self.i += 2;
                let script = self.parse_list(&[])?;
                self.linebreak();
                if self.bump() != Some(')') {
                    return Err(self.eof_err("unterminated command substitution `$(`"));
                }
                Ok(WordPart::CmdSub(Arc::new(script)))
            }
            Some('{') => {
                self.i += 2;
                self.param_braced()
            }
            Some('\'') => {
                self.i += 2;
                Ok(WordPart::QLit(self.ansi_c()?))
            }
            Some('"') => {
                self.i += 2;
                Ok(WordPart::DQuoted(self.dquoted()?))
            }
            Some(c) if is_name_start(c) => {
                self.i += 1;
                let mut name = String::new();
                while let Some(c) = self.peek() {
                    if is_name_char(c) {
                        name.push(c);
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                Ok(WordPart::Param(ParamExp { name, op: ParamOp::Plain }))
            }
            Some(c) if c.is_ascii_digit() || matches!(c, '@' | '*' | '#' | '?' | '-' | '$' | '!') => {
                self.i += 2;
                Ok(WordPart::Param(ParamExp { name: c.to_string(), op: ParamOp::Plain }))
            }
            _ => {
                self.i += 1;
                Ok(WordPart::Lit("$".into()))
            }
        }
    }

    fn ansi_c(&mut self) -> PResult<String> {
        let mut s = String::new();
        loop {
            match self.bump() {
                None => return Err(self.eof_err("unterminated $'...'")),
                Some('\'') => return Ok(s),
                Some('\\') => match self.bump() {
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some('r') => s.push('\r'),
                    Some('a') => s.push('\x07'),
                    Some('b') => s.push('\x08'),
                    Some('e') | Some('E') => s.push('\x1b'),
                    Some('f') => s.push('\x0c'),
                    Some('v') => s.push('\x0b'),
                    Some('0') => s.push('\0'),
                    Some('x') => {
                        let mut h = String::new();
                        while h.len() < 2 && self.peek().map(|c| c.is_ascii_hexdigit()).unwrap_or(false) {
                            h.push(self.bump().unwrap());
                        }
                        if let Some(ch) = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                            s.push(ch);
                        }
                    }
                    Some(c) => s.push(c),
                    None => return Err(self.eof_err("unterminated $'...'")),
                },
                Some(c) => s.push(c),
            }
        }
    }

    fn read_param_name(&mut self) -> String {
        let mut name = String::new();
        match self.peek() {
            Some(c) if is_name_start(c) => {
                while let Some(c) = self.peek() {
                    if is_name_char(c) {
                        name.push(c);
                        self.i += 1;
                    } else {
                        break;
                    }
                }
            }
            Some(c) if c.is_ascii_digit() => {
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        name.push(c);
                        self.i += 1;
                    } else {
                        break;
                    }
                }
            }
            Some(c) if matches!(c, '@' | '*' | '#' | '?' | '-' | '$' | '!') => {
                name.push(c);
                self.i += 1;
            }
            _ => {}
        }
        name
    }

    fn param_braced(&mut self) -> PResult<WordPart> {
        // ${#name}
        if self.peek() == Some('#') && self.peek_at(1).map(|c| c != '}' && (is_name_char(c) || matches!(c, '@' | '*' | '?'))).unwrap_or(false) {
            self.i += 1;
            let name = self.read_param_name();
            if self.bump() != Some('}') {
                return Err(self.err("bad substitution"));
            }
            return Ok(WordPart::Param(ParamExp { name, op: ParamOp::Length }));
        }
        let name = self.read_param_name();
        if name.is_empty() {
            return Err(self.err("bad substitution"));
        }
        let brace = |c: char| c == '}';
        let op = match self.peek() {
            Some('}') => ParamOp::Plain,
            Some(':') if matches!(self.peek_at(1), Some('-' | '=' | '?' | '+')) => {
                let o = self.peek_at(1).unwrap();
                self.i += 2;
                let word = self.word_until(&brace, false, true)?;
                mk_default(o, true, word)
            }
            Some(':') => {
                self.i += 1;
                let mut offset = String::new();
                while let Some(c) = self.peek() {
                    if c == ':' || c == '}' {
                        break;
                    }
                    offset.push(c);
                    self.i += 1;
                }
                let mut length = None;
                if self.peek() == Some(':') {
                    self.i += 1;
                    let mut l = String::new();
                    while let Some(c) = self.peek() {
                        if c == '}' {
                            break;
                        }
                        l.push(c);
                        self.i += 1;
                    }
                    length = Some(l);
                }
                ParamOp::Substring { offset, length }
            }
            Some(o @ ('-' | '=' | '?' | '+')) => {
                self.i += 1;
                let word = self.word_until(&brace, false, true)?;
                mk_default(o, false, word)
            }
            Some(o @ ('#' | '%')) => {
                self.i += 1;
                let longest = self.peek() == Some(o);
                if longest {
                    self.i += 1;
                }
                let pattern = self.word_until(&brace, false, true)?;
                if o == '#' {
                    ParamOp::TrimPrefix { longest, pattern }
                } else {
                    ParamOp::TrimSuffix { longest, pattern }
                }
            }
            Some('/') => {
                self.i += 1;
                let mut all = false;
                let mut anchor = Anchor::None;
                match self.peek() {
                    Some('/') => {
                        all = true;
                        self.i += 1;
                    }
                    Some('#') => {
                        anchor = Anchor::Start;
                        self.i += 1;
                    }
                    Some('%') => {
                        anchor = Anchor::End;
                        self.i += 1;
                    }
                    _ => {}
                }
                let pattern = self.word_until(&|c| c == '/' || c == '}', false, true)?;
                let with = if self.peek() == Some('/') {
                    self.i += 1;
                    self.word_until(&brace, false, true)?
                } else {
                    Vec::new()
                };
                ParamOp::Replace { all, anchor, pattern, with }
            }
            Some(o @ ('^' | ',')) => {
                self.i += 1;
                let all = self.peek() == Some(o);
                if all {
                    self.i += 1;
                }
                ParamOp::Case { upper: o == '^', all }
            }
            None => return Err(self.eof_err("bad substitution: missing `}`")),
            Some(_) => return Err(self.err("bad substitution")),
        };
        if self.bump() != Some('}') {
            return Err(self.eof_err("bad substitution: missing `}`"));
        }
        Ok(WordPart::Param(ParamExp { name, op }))
    }
}

fn mk_default(o: char, colon: bool, word: Word) -> ParamOp {
    match o {
        '-' => ParamOp::Default { colon, word },
        '=' => ParamOp::Assign { colon, word },
        '?' => ParamOp::Error { colon, word },
        _ => ParamOp::Alt { colon, word },
    }
}

fn is_cond_binop(t: &str) -> bool {
    matches!(t, "==" | "=" | "!=" | "=~" | "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" | "-nt" | "-ot" | "-ef")
}

/// Concatenate literal (non-expansion) text of a word.
pub fn literal_text(w: &Word) -> String {
    let mut s = String::new();
    for p in w {
        match p {
            WordPart::Lit(t) | WordPart::QLit(t) => s.push_str(t),
            WordPart::DQuoted(ps) => s.push_str(&literal_text(ps)),
            WordPart::Tilde => s.push('~'),
            _ => {}
        }
    }
    s
}

fn as_assignment(w: &Word) -> Option<(String, Word, bool)> {
    let first = match w.first() {
        Some(WordPart::Lit(t)) => t,
        _ => return None,
    };
    let eq = first.find('=')?;
    let (mut name, append) = (&first[..eq], false);
    let mut append = append;
    if let Some(n) = name.strip_suffix('+') {
        name = n;
        append = true;
    }
    if name.is_empty() || !name.chars().next().map(is_name_start).unwrap_or(false) || !name.chars().all(is_name_char) {
        return None;
    }
    let mut value = Vec::new();
    let rest = &first[eq + 1..];
    if !rest.is_empty() {
        value.push(WordPart::Lit(rest.to_string()));
    }
    value.extend(w[1..].iter().cloned());
    Some((name.to_string(), value, append))
}

/// Parse an unquoted here-document body: only `$`, `` ` `` and `\` are special.
fn parse_heredoc_body(body: &str) -> Vec<WordPart> {
    let mut p = Parser { c: body.chars().collect(), i: 0, pending: Vec::new() };
    let mut parts = Vec::new();
    let mut lit = String::new();
    while let Some(c) = p.peek() {
        match c {
            '\\' => {
                p.i += 1;
                match p.peek() {
                    Some(ch @ ('$' | '`' | '\\')) => {
                        lit.push(ch);
                        p.i += 1;
                    }
                    Some('\n') => p.i += 1,
                    _ => lit.push('\\'),
                }
            }
            '$' | '`' => {
                let save = p.i;
                let r = if c == '$' { p.dollar() } else { p.backtick() };
                match r {
                    Ok(part) => {
                        if !lit.is_empty() {
                            parts.push(WordPart::Lit(std::mem::take(&mut lit)));
                        }
                        parts.push(part);
                    }
                    Err(_) => {
                        p.i = save + 1;
                        lit.push(c);
                    }
                }
            }
            _ => {
                lit.push(c);
                p.i += 1;
            }
        }
    }
    if !lit.is_empty() {
        parts.push(WordPart::Lit(lit));
    }
    parts
}

/// Parse text as a here-document-style string (used for arithmetic and `eval`-like expansion).
pub fn parse_expandable(text: &str) -> Vec<WordPart> {
    parse_heredoc_body(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Script {
        parse(s).unwrap_or_else(|e| panic!("{}: {}", s, e))
    }

    #[test]
    fn parses_common_forms() {
        ok("echo hello world");
        ok("a=1 b=$a; echo \"$a\" '$b' $(echo x) `echo y` $((1+2))");
        ok("if true; then echo a; elif false; then echo b; else echo c; fi");
        ok("for x in a b c; do echo $x; done");
        ok("for ((i=0; i<3; i++)); do echo $i; done");
        ok("while read -r l; do echo $l; done < f");
        ok("case $x in a|b) echo ab;; *) echo other;; esac");
        ok("f() { echo hi; }; function g { echo g; }");
        ok("cat <<EOF > out\nline $x\nEOF\necho after");
        ok("cat <<'EOF'\n$literal\nEOF");
        ok("[[ -f x && $a == b* || ! -d y ]]");
        ok("[[ $v =~ ^(a|b)[0-9]+$ ]]");
        ok("echo ${x:-default value} ${#x} ${x%%.*} ${x/a/b} ${x:1:2}");
        ok("a | b | c && d || e; (sub; shell) > /dev/null 2>&1");
        ok("echo a &\nwait");
        ok("x=$(\n  echo multi\n)");
        ok("# comment only\necho a # trailing");
        ok("mkdir -p a/{b,c}");
    }

    #[test]
    fn errors() {
        assert!(parse("if true; then").unwrap_err().incomplete);
        assert!(parse("echo 'abc").unwrap_err().incomplete);
        assert!(!parse("fi").unwrap_err().incomplete);
        assert!(parse("echo )").is_err());
        assert!(parse("| a").is_err());
    }

    #[test]
    fn heredoc_bodies() {
        let s = ok("cat <<-EOF\n\thello\n\tEOF\n");
        if let Cmd::Simple(c) = &s[0].and_or.first.cmds[0] {
            if let RedirTarget::HereDoc(slot) = &c.redirects[0].target {
                assert_eq!(literal_text(slot.get().unwrap()), "hello\n");
                return;
            }
        }
        panic!("no heredoc");
    }
}
