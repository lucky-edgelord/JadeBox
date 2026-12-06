//! grep, sed, diff.

use crate::util::{self, lines};
use jadebox_shell::CommandContext;
use jadebox_vfs::path::join;
use jadebox_vfs::WriteMode;
use regex_lite::{Regex, RegexBuilder};

/// Convert a POSIX basic regular expression to the extended syntax regex-lite understands.
pub fn bre_to_ere(p: &str) -> String {
    let mut out = String::new();
    let c: Vec<char> = p.chars().collect();
    let mut i = 0;
    let mut in_class = false;
    while i < c.len() {
        let ch = c[i];
        if in_class {
            out.push(ch);
            if ch == ']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '[' => {
                in_class = true;
                out.push('[');
                if i + 1 < c.len() && c[i + 1] == '^' {
                    out.push('^');
                    i += 1;
                }
                if i + 1 < c.len() && c[i + 1] == ']' {
                    out.push_str("\\]");
                    i += 1;
                }
            }
            '\\' if i + 1 < c.len() => {
                let n = c[i + 1];
                match n {
                    '(' | ')' | '{' | '}' | '|' | '+' | '?' => out.push(n),
                    '<' | '>' => out.push_str("\\b"),
                    _ => {
                        out.push('\\');
                        out.push(n);
                    }
                }
                i += 1;
            }
            '(' | ')' | '{' | '}' | '|' | '+' | '?' => {
                out.push('\\');
                out.push(ch);
            }
            '*' if i == 0 || out.ends_with('(') || out.ends_with('^') => out.push_str("\\*"),
            _ => out.push(ch),
        }
        i += 1;
    }
    out
}

fn build(pattern: &str, ere: bool, fixed: bool, icase: bool, word: bool, line: bool) -> Result<Regex, String> {
    let mut p = if fixed { regex_lite::escape(pattern) } else if ere { pattern.to_string() } else { bre_to_ere(pattern) };
    if word {
        p = format!(r"\b(?:{})\b", p);
    }
    if line {
        p = format!("^(?:{})$", p);
    }
    RegexBuilder::new(&p).case_insensitive(icase).build().map_err(|e| e.to_string())
}

pub fn grep(ctx: &mut CommandContext<'_>) -> i32 {
    let o = match util::parse(ctx.args(), "ivncLlrREFoqwxhHsIZ", "eABCm") {
        Ok(o) => o,
        Err(e) => return ctx.usage(e),
    };
    let mut operands = o.operands.clone();
    let mut patterns: Vec<String> = o.values('e').iter().map(|s| s.to_string()).collect();
    if patterns.is_empty() {
        if operands.is_empty() {
            return ctx.usage("usage: grep [OPTION]... PATTERNS [FILE]...");
        }
        patterns.push(operands.remove(0));
    }
    let ere = o.has('E');
    let fixed = o.has('F');
    let combined = if fixed {
        patterns.iter().map(|p| regex_lite::escape(p)).collect::<Vec<_>>().join("|")
    } else {
        patterns.iter().map(|p| if ere { p.clone() } else { bre_to_ere(p) }).collect::<Vec<_>>().join("|")
    };
    let re = match build(&combined, true, false, o.has('i'), o.has('w'), o.has('x')) {
        Ok(r) => r,
        Err(e) => return ctx.usage(format!("invalid regex: {}", e)),
    };
    let recursive = o.has('r') || o.has('R');
    if operands.is_empty() && recursive {
        operands.push(".".into());
    }
    // Expand directories when recursive.
    let mut files: Vec<String> = Vec::new();
    let mut st_err = false;
    for f in &operands {
        if f == "-" {
            files.push(f.clone());
            continue;
        }
        let p = match ctx.path(f) {
            Ok(p) => p,
            Err(e) => {
                ctx.fail(e);
                st_err = true;
                continue;
            }
        };
        match ctx.fs.stat(&p) {
            Ok(m) if m.is_dir() => {
                if !recursive {
                    if !o.has('s') {
                        ctx.fail(format!("{}: Is a directory", f));
                    }
                    continue;
                }
                let mut stack = vec![(f.trim_end_matches('/').to_string(), p)];
                while let Some((shown, abs)) = stack.pop() {
                    for e in ctx.fs.list_dir(&abs).unwrap_or_default().into_iter().rev() {
                        let s = if shown.is_empty() { e.name.clone() } else { format!("{}/{}", shown, e.name) };
                        if e.metadata.is_dir() {
                            stack.push((s, join(&abs, &e.name)));
                        } else {
                            files.push(s);
                        }
                    }
                }
            }
            Ok(_) => files.push(f.clone()),
            Err(e) => {
                if !o.has('s') {
                    ctx.fail(e);
                }
                st_err = true;
            }
        }
    }
    let from_stdin = files.is_empty() && operands.is_empty();
    if from_stdin {
        files.push("-".into());
    }
    let show_name = (files.len() > 1 || recursive) && !o.has('h') || o.has('H');
    let after: usize = o.value('A').or(o.value('C')).and_then(|v| v.parse().ok()).unwrap_or(0);
    let before: usize = o.value('B').or(o.value('C')).and_then(|v| v.parse().ok()).unwrap_or(0);
    let max: Option<usize> = o.value('m').and_then(|v| v.parse().ok());
    let invert = o.has('v');
    let mut any = false;
    let mut out = String::new();
    for f in &files {
        let data = if f == "-" {
            ctx.read_stdin().unwrap_or_default()
        } else {
            match ctx.path(f).and_then(|p| ctx.fs.read(&p)) {
                Ok(d) => d,
                Err(e) => {
                    if !o.has('s') {
                        ctx.fail(e);
                    }
                    st_err = true;
                    continue;
                }
            }
        };
        if o.has('I') && data.contains(&0) {
            continue;
        }
        let name = if f == "-" { "(standard input)" } else { f.as_str() };
        let ls = lines(&data);
        let mut count = 0;
        let mut last_printed: Option<usize> = None;
        let mut pending_after = 0;
        for (i, l) in ls.iter().enumerate() {
            let hit = re.is_match(l) != invert;
            if hit && max.map(|m| count >= m).unwrap_or(false) {
                break;
            }
            if hit {
                count += 1;
                any = true;
                if o.has('q') {
                    return 0;
                }
                if o.has('l') || o.has('L') || o.has('c') {
                    continue;
                }
                let start = i.saturating_sub(before);
                let from = last_printed.map(|p| (p + 1).max(start)).unwrap_or(start);
                if (before > 0 || after > 0) && last_printed.map(|p| from > p + 1).unwrap_or(from > 0 && count > 1) {
                    out.push_str("--\n");
                }
                for (j, ctx_line) in ls.iter().enumerate().take(i).skip(from) {
                    out.push_str(&prefix(show_name, name, o.has('n'), j + 1, '-'));
                    out.push_str(ctx_line);
                    out.push('\n');
                }
                if o.has('o') && !invert {
                    for m in re.find_iter(l) {
                        out.push_str(&prefix(show_name, name, o.has('n'), i + 1, ':'));
                        out.push_str(m.as_str());
                        out.push('\n');
                    }
                } else {
                    out.push_str(&prefix(show_name, name, o.has('n'), i + 1, ':'));
                    out.push_str(l);
                    out.push('\n');
                }
                last_printed = Some(i);
                pending_after = after;
            } else if pending_after > 0 {
                out.push_str(&prefix(show_name, name, o.has('n'), i + 1, '-'));
                out.push_str(l);
                out.push('\n');
                last_printed = Some(i);
                pending_after -= 1;
            }
        }
        if o.has('c') {
            out.push_str(&if show_name { format!("{}:{}\n", name, count) } else { format!("{}\n", count) });
        }
        if o.has('l') && count > 0 {
            out.push_str(name);
            out.push('\n');
        }
        if o.has('L') && count == 0 {
            out.push_str(name);
            out.push('\n');
        }
        if out.len() > 64 * 1024 {
            let _ = ctx.stdout.write_all(out.as_bytes());
            out.clear();
        }
    }
    let _ = ctx.stdout.write_all(out.as_bytes());
    if st_err && !any {
        2
    } else if any {
        0
    } else {
        1
    }
}

fn prefix(show_name: bool, name: &str, number: bool, n: usize, sep: char) -> String {
    let mut s = String::new();
    if show_name {
        s.push_str(name);
        s.push(sep);
    }
    if number {
        s.push_str(&n.to_string());
        s.push(sep);
    }
    s
}

// ----------------------------------------------------------------- sed

enum Addr {
    Line(usize),
    Last,
    Re(Regex),
}

enum Kind {
    Subst { re: Regex, rep: String, global: bool, nth: usize, print: bool },
    Delete,
    Print,
    Quit,
    Append(String),
    Insert(String),
    Change(String),
    Translate(Vec<char>, Vec<char>),
    LineNo,
}

struct SedCmd {
    a1: Option<Addr>,
    a2: Option<Addr>,
    neg: bool,
    kind: Kind,
    active: bool,
}

struct SP<'a> {
    c: Vec<char>,
    i: usize,
    ere: bool,
    _p: std::marker::PhantomData<&'a ()>,
}

impl SP<'_> {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }
    fn ws(&mut self) {
        while matches!(self.peek(), Some(' ') | Some('\t')) {
            self.i += 1;
        }
    }
    fn delimited(&mut self, d: char) -> Result<String, String> {
        let mut s = String::new();
        loop {
            match self.peek() {
                None => return Err("unterminated `s' command".into()),
                Some('\\') if self.c.get(self.i + 1) == Some(&d) => {
                    s.push(d);
                    self.i += 2;
                }
                Some('\\') => {
                    s.push('\\');
                    if let Some(n) = self.c.get(self.i + 1) {
                        s.push(*n);
                    }
                    self.i += 2;
                }
                Some(ch) if ch == d => {
                    self.i += 1;
                    return Ok(s);
                }
                Some(ch) => {
                    s.push(ch);
                    self.i += 1;
                }
            }
        }
    }
    fn regex(&self, p: &str, icase: bool) -> Result<Regex, String> {
        let p = if self.ere { p.to_string() } else { bre_to_ere(p) };
        RegexBuilder::new(&p).case_insensitive(icase).build().map_err(|e| format!("invalid regex: {}", e))
    }
    fn addr(&mut self) -> Result<Option<Addr>, String> {
        match self.peek() {
            Some(c) if c.is_ascii_digit() => {
                let mut n = String::new();
                while let Some(c) = self.peek().filter(|c| c.is_ascii_digit()) {
                    n.push(c);
                    self.i += 1;
                }
                Ok(Some(Addr::Line(n.parse().unwrap())))
            }
            Some('$') => {
                self.i += 1;
                Ok(Some(Addr::Last))
            }
            Some('/') => {
                self.i += 1;
                let p = self.delimited('/')?;
                let icase = self.peek() == Some('I');
                if icase {
                    self.i += 1;
                }
                Ok(Some(Addr::Re(self.regex(&p, icase)?)))
            }
            _ => Ok(None),
        }
    }
    fn text_arg(&mut self) -> String {
        // a\ text, a text, a\<newline>text
        if self.peek() == Some('\\') {
            self.i += 1;
            if self.peek() == Some('\n') {
                self.i += 1;
            }
        }
        self.ws();
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c == '\n' {
                break;
            }
            if c == '\\' && self.c.get(self.i + 1) == Some(&'\n') {
                s.push('\n');
                self.i += 2;
                continue;
            }
            s.push(c);
            self.i += 1;
        }
        s
    }
    fn parse(&mut self) -> Result<Vec<SedCmd>, String> {
        let mut cmds = Vec::new();
        loop {
            while matches!(self.peek(), Some(' ' | '\t' | '\n' | ';')) {
                self.i += 1;
            }
            if self.peek().is_none() {
                break;
            }
            let a1 = self.addr()?;
            let mut a2 = None;
            if a1.is_some() && self.peek() == Some(',') {
                self.i += 1;
                a2 = self.addr()?;
                if a2.is_none() {
                    return Err("unexpected `,'".into());
                }
            }
            self.ws();
            let mut neg = false;
            if self.peek() == Some('!') {
                neg = true;
                self.i += 1;
                self.ws();
            }
            let c = self.peek().ok_or("missing command")?;
            self.i += 1;
            let kind = match c {
                's' => {
                    let d = self.peek().ok_or("unterminated `s' command")?;
                    self.i += 1;
                    let pat = self.delimited(d)?;
                    let rep = self.delimited(d)?;
                    let (mut global, mut nth, mut print, mut icase) = (false, 1, false, false);
                    while let Some(f) = self.peek() {
                        match f {
                            'g' => global = true,
                            'p' => print = true,
                            'i' | 'I' => icase = true,
                            d if d.is_ascii_digit() => nth = d.to_digit(10).unwrap() as usize,
                            _ => break,
                        }
                        self.i += 1;
                    }
                    Kind::Subst { re: self.regex(&pat, icase)?, rep: convert_rep(&rep), global, nth, print }
                }
                'd' => Kind::Delete,
                'p' => Kind::Print,
                'q' => Kind::Quit,
                '=' => Kind::LineNo,
                'a' => Kind::Append(self.text_arg()),
                'i' => Kind::Insert(self.text_arg()),
                'c' => Kind::Change(self.text_arg()),
                'y' => {
                    let d = self.peek().ok_or("unterminated `y' command")?;
                    self.i += 1;
                    let a: Vec<char> = self.delimited(d)?.chars().collect();
                    let b: Vec<char> = self.delimited(d)?.chars().collect();
                    if a.len() != b.len() {
                        return Err("strings for `y' command are different lengths".into());
                    }
                    Kind::Translate(a, b)
                }
                other => return Err(format!("unknown command: `{}'", other)),
            };
            cmds.push(SedCmd { a1, a2, neg, kind, active: false });
        }
        Ok(cmds)
    }
}

/// sed replacement → regex-lite replacement syntax.
fn convert_rep(r: &str) -> String {
    let mut out = String::new();
    let c: Vec<char> = r.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\\' if i + 1 < c.len() => {
                let n = c[i + 1];
                if n.is_ascii_digit() {
                    out.push_str(&format!("${{{}}}", n));
                } else if n == 'n' {
                    out.push('\n');
                } else if n == 't' {
                    out.push('\t');
                } else if n == '$' {
                    out.push_str("$$");
                } else {
                    out.push(n);
                }
                i += 2;
            }
            '&' => {
                out.push_str("${0}");
                i += 1;
            }
            '$' => {
                out.push_str("$$");
                i += 1;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

fn addr_match(a: &Addr, line: &str, n: usize, last: bool) -> bool {
    match a {
        Addr::Line(k) => *k == n,
        Addr::Last => last,
        Addr::Re(r) => r.is_match(line),
    }
}

fn run_sed(cmds: &mut [SedCmd], input: &str, quiet: bool) -> String {
    let ls: Vec<&str> = input.split_inclusive('\n').collect();
    let mut out = String::new();
    let total = ls.len();
    'lines: for (idx, raw) in ls.iter().enumerate() {
        let n = idx + 1;
        let last = n == total;
        let had_nl = raw.ends_with('\n');
        let mut ps = raw.strip_suffix('\n').unwrap_or(raw).to_string();
        let mut appends: Vec<String> = Vec::new();
        let mut deleted = false;
        let mut quit = false;
        for cmd in cmds.iter_mut() {
            let selected = match (&cmd.a1, &cmd.a2) {
                (None, _) => true,
                (Some(a), None) => addr_match(a, &ps, n, last),
                (Some(a), Some(b)) => {
                    if cmd.active {
                        let end = match b {
                            Addr::Line(k) => n >= *k,
                            _ => addr_match(b, &ps, n, last),
                        };
                        if end {
                            cmd.active = false;
                        }
                        true
                    } else if addr_match(a, &ps, n, last) {
                        let ends_now = matches!(b, Addr::Line(k) if *k <= n);
                        cmd.active = !ends_now;
                        true
                    } else {
                        false
                    }
                }
            };
            if selected == cmd.neg {
                continue;
            }
            match &cmd.kind {
                Kind::Subst { re, rep, global, nth, print } => {
                    let mut changed = false;
                    if *global && *nth <= 1 {
                        let r = re.replace_all(&ps, rep.as_str()).into_owned();
                        changed = r != ps || re.is_match(&ps);
                        ps = r;
                    } else {
                        let mut count = 0;
                        let mut result = String::new();
                        let mut last_end = 0;
                        for caps in re.captures_iter(&ps) {
                            let m = caps.get(0).unwrap();
                            count += 1;
                            if count >= *nth && (count == *nth || *global) {
                                result.push_str(&ps[last_end..m.start()]);
                                caps.expand(rep, &mut result);
                                last_end = m.end();
                                changed = true;
                            }
                        }
                        if changed {
                            result.push_str(&ps[last_end..]);
                            ps = result;
                        }
                    }
                    if changed && *print {
                        out.push_str(&ps);
                        out.push('\n');
                    }
                }
                Kind::Delete => {
                    deleted = true;
                    break;
                }
                Kind::Print => {
                    out.push_str(&ps);
                    out.push('\n');
                }
                Kind::Quit => {
                    quit = true;
                    break;
                }
                Kind::LineNo => out.push_str(&format!("{}\n", n)),
                Kind::Append(t) => appends.push(t.clone()),
                Kind::Insert(t) => {
                    out.push_str(t);
                    out.push('\n');
                }
                Kind::Change(t) => {
                    if !cmd.active {
                        out.push_str(t);
                        out.push('\n');
                    }
                    deleted = true;
                    break;
                }
                Kind::Translate(a, b) => {
                    ps = ps.chars().map(|ch| a.iter().position(|&x| x == ch).map(|i| b[i]).unwrap_or(ch)).collect();
                }
            }
        }
        if !deleted && !quiet {
            out.push_str(&ps);
            if had_nl || !appends.is_empty() {
                out.push('\n');
            }
        }
        for a in appends {
            out.push_str(&a);
            out.push('\n');
        }
        if quit {
            break 'lines;
        }
    }
    out
}

pub fn sed(ctx: &mut CommandContext<'_>) -> i32 {
    // -i may carry an attached suffix (-i.bak); we accept and ignore it.
    let args: Vec<String> = ctx.args().iter().map(|a| if a.starts_with("-i") && a.len() > 2 && !a.starts_with("-in") { "-i".to_string() } else { a.clone() }).collect();
    let o = match util::parse(&args, "nirEsuz", "ef") {
        Ok(o) => o,
        Err(e) => return ctx.usage(e),
    };
    let mut operands = o.operands.clone();
    let mut script: Vec<String> = o.values('e').iter().map(|s| s.to_string()).collect();
    for f in o.values('f') {
        match ctx.path(f).and_then(|p| ctx.fs.read_to_string(&p)) {
            Ok(s) => script.push(s),
            Err(e) => return ctx.fail(e),
        }
    }
    if script.is_empty() {
        if operands.is_empty() {
            return ctx.usage("usage: sed [-n] [-i] [-E] SCRIPT [FILE]...");
        }
        script.push(operands.remove(0));
    }
    let src = script.join("\n");
    let mut p = SP { c: src.chars().collect(), i: 0, ere: o.has('E') || o.has('r'), _p: std::marker::PhantomData };
    let mut cmds = match p.parse() {
        Ok(c) => c,
        Err(e) => return ctx.usage(format!("-e expression: {}", e)),
    };
    let quiet = o.has('n');
    if o.has('i') {
        if operands.is_empty() {
            return ctx.usage("no input files");
        }
        let mut st = 0;
        for f in &operands {
            let r = ctx.path(f).and_then(|p| ctx.fs.read(&p).map(|d| (p, d)));
            match r {
                Ok((p, d)) => {
                    for c in cmds.iter_mut() {
                        c.active = false;
                    }
                    let res = run_sed(&mut cmds, &String::from_utf8_lossy(&d), quiet);
                    if let Err(e) = ctx.fs.write(&p, res.as_bytes(), WriteMode::Truncate) {
                        ctx.fail(e);
                        st = 4;
                    }
                }
                Err(e) => {
                    ctx.fail(e);
                    st = 2;
                }
            }
        }
        return st;
    }
    let (data, st) = util::inputs(ctx, &operands);
    let joined: Vec<u8> = data.into_iter().flat_map(|(_, d)| d).collect();
    let res = run_sed(&mut cmds, &String::from_utf8_lossy(&joined), quiet);
    let _ = ctx.stdout.write_all(res.as_bytes());
    if st != 0 {
        2
    } else {
        0
    }
}

pub fn diff(ctx: &mut CommandContext<'_>) -> i32 {
    let o = match util::parse(ctx.args(), "uqNa", "U") {
        Ok(o) => o,
        Err(e) => return ctx.usage(e),
    };
    if o.operands.len() != 2 {
        return ctx.usage("usage: diff [-u] [-q] FILE1 FILE2");
    }
    let mut texts = Vec::new();
    for f in &o.operands {
        let r = if f == "-" { ctx.read_stdin().map_err(|e| jadebox_vfs::VfsError::Io(f.clone(), e.to_string())) } else { ctx.path(f).and_then(|p| ctx.fs.read(&p)) };
        match r {
            Ok(d) => texts.push(String::from_utf8_lossy(&d).into_owned()),
            Err(_) if o.has('N') => texts.push(String::new()),
            Err(e) => {
                ctx.fail(e);
                return 2;
            }
        }
    }
    if texts[0] == texts[1] {
        return 0;
    }
    if o.has('q') {
        let _ = writeln!(ctx.stdout, "Files {} and {} differ", o.operands[0], o.operands[1]);
        return 1;
    }
    let radius: usize = o.value('U').and_then(|v| v.parse().ok()).unwrap_or(3);
    let d = similar::TextDiff::from_lines(&texts[0], &texts[1]);
    let s = d.unified_diff().context_radius(radius).header(&o.operands[0], &o.operands[1]).to_string();
    let _ = ctx.stdout.write_all(s.as_bytes());
    1
}
