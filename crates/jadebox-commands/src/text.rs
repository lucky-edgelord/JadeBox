//! Text commands.

use crate::util::{self, inputs, lines, unescape};
use jadebox_shell::CommandContext;
use jadebox_vfs::WriteMode;


macro_rules! opts {
    ($ctx:expr, $allowed:expr, $valued:expr) => {
        match util::parse($ctx.args(), $allowed, $valued) {
            Ok(o) => o,
            Err(e) => return $ctx.usage(e),
        }
    };
}

pub fn echo(ctx: &mut CommandContext<'_>) -> i32 {
    let args = ctx.args().to_vec();
    let (mut newline, mut escapes) = (true, false);
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.len() > 1 && a.starts_with('-') && a[1..].chars().all(|c| matches!(c, 'n' | 'e' | 'E')) {
            for c in a[1..].chars() {
                match c {
                    'n' => newline = false,
                    'e' => escapes = true,
                    _ => escapes = false,
                }
            }
            i += 1;
        } else {
            break;
        }
    }
    let mut s = args[i..].join(" ");
    if escapes {
        let (t, stop) = unescape(&s);
        s = t;
        if stop {
            newline = false;
        }
    }
    if newline {
        s.push('\n');
    }
    let _ = ctx.stdout.write_all(s.as_bytes());
    0
}

pub fn printf(ctx: &mut CommandContext<'_>) -> i32 {
    let args = ctx.args().to_vec();
    let Some(fmt) = args.first() else {
        return ctx.usage("usage: printf FORMAT [ARGUMENT]...");
    };
    let rest = &args[1..];
    let mut idx = 0;
    let mut out = String::new();
    let mut status = 0;
    loop {
        let (s, stop, consumed) = format_once(fmt, &rest[idx.min(rest.len())..], &mut status);
        out.push_str(&s);
        idx += consumed;
        if stop || consumed == 0 || idx >= rest.len() {
            break;
        }
    }
    let _ = ctx.stdout.write_all(out.as_bytes());
    if status != 0 {
        let _ = writeln!(ctx.stderr, "printf: invalid number");
    }
    status
}

/// Apply a printf format once; returns (text, stop, args consumed).
fn format_once(fmt: &str, args: &[String], status: &mut i32) -> (String, bool, usize) {
    let c: Vec<char> = fmt.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut used = 0;
    let next = |used: &mut usize| -> String {
        let v = args.get(*used).cloned().unwrap_or_default();
        *used += 1;
        v
    };
    while i < c.len() {
        match c[i] {
            '\\' => {
                let mut j = i + 1;
                while j < c.len() && j < i + 4 && (c[j].is_ascii_alphanumeric() || c[j] == '\\') {
                    j += 1;
                    if !c[i + 1].is_digit(8) && c[i + 1] != 'x' {
                        break;
                    }
                }
                let piece: String = c[i..j.max(i + 2).min(c.len())].iter().collect();
                let (t, stop) = unescape(&piece);
                out.push_str(&t);
                if stop {
                    return (out, true, used);
                }
                i += piece.chars().count();
            }
            '%' if i + 1 < c.len() && c[i + 1] == '%' => {
                out.push('%');
                i += 2;
            }
            '%' => {
                let mut j = i + 1;
                let mut flags = String::new();
                while j < c.len() && "-+ #0".contains(c[j]) {
                    flags.push(c[j]);
                    j += 1;
                }
                let mut width = String::new();
                while j < c.len() && (c[j].is_ascii_digit() || c[j] == '*') {
                    if c[j] == '*' {
                        width.push_str(&next(&mut used));
                    } else {
                        width.push(c[j]);
                    }
                    j += 1;
                }
                let mut prec: Option<usize> = None;
                if j < c.len() && c[j] == '.' {
                    j += 1;
                    let mut p = String::new();
                    while j < c.len() && c[j].is_ascii_digit() {
                        p.push(c[j]);
                        j += 1;
                    }
                    prec = Some(p.parse().unwrap_or(0));
                }
                // skip length modifiers
                while j < c.len() && "hlLqjzt".contains(c[j]) {
                    j += 1;
                }
                if j >= c.len() {
                    out.push_str(&c[i..].iter().collect::<String>());
                    break;
                }
                let conv = c[j];
                let w: usize = width.trim_start_matches('-').parse().unwrap_or(0);
                let left = flags.contains('-') || width.starts_with('-');
                let zero = flags.contains('0') && !left;
                let body = match conv {
                    's' => {
                        let mut v = next(&mut used);
                        if let Some(p) = prec {
                            v = v.chars().take(p).collect();
                        }
                        v
                    }
                    'b' => {
                        let (t, stop) = unescape(&next(&mut used));
                        if stop {
                            out.push_str(&t);
                            return (out, true, used);
                        }
                        t
                    }
                    'c' => next(&mut used).chars().next().map(|c| c.to_string()).unwrap_or_default(),
                    'd' | 'i' | 'u' | 'x' | 'X' | 'o' => {
                        let raw = next(&mut used);
                        let n = parse_num(&raw).unwrap_or_else(|| {
                            if !raw.is_empty() {
                                *status = 1;
                            }
                            0
                        });
                        let digits = match conv {
                            'x' => format!("{:x}", n),
                            'X' => format!("{:X}", n),
                            'o' => format!("{:o}", n),
                            _ => n.abs().to_string(),
                        };
                        let sign = if n < 0 && matches!(conv, 'd' | 'i' | 'u') {
                            "-"
                        } else if flags.contains('+') {
                            "+"
                        } else {
                            ""
                        };
                        if zero && w > sign.len() + digits.len() {
                            format!("{}{}{}", sign, "0".repeat(w - sign.len() - digits.len()), digits)
                        } else {
                            format!("{}{}", sign, digits)
                        }
                    }
                    'f' | 'F' | 'e' | 'E' | 'g' | 'G' => {
                        let raw = next(&mut used);
                        let n: f64 = raw.trim().parse().unwrap_or_else(|_| {
                            if !raw.is_empty() {
                                *status = 1;
                            }
                            0.0
                        });
                        let p = prec.unwrap_or(6);
                        let s = match conv {
                            'e' | 'E' => {
                                let s = format!("{:.*e}", p, n);
                                if conv == 'E' {
                                    s.to_uppercase()
                                } else {
                                    s
                                }
                            }
                            'g' | 'G' => format!("{}", n),
                            _ => format!("{:.*}", p, n),
                        };
                        if zero && w > s.len() {
                            let (sign, digits) = if let Some(d) = s.strip_prefix('-') { ("-", d) } else { ("", s.as_str()) };
                            format!("{}{}{}", sign, "0".repeat(w - s.len()), digits)
                        } else {
                            s
                        }
                    }
                    other => format!("%{}", other),
                };
                let len = body.chars().count();
                if len < w {
                    if left {
                        out.push_str(&body);
                        out.push_str(&" ".repeat(w - len));
                    } else {
                        out.push_str(&" ".repeat(w - len));
                        out.push_str(&body);
                    }
                } else {
                    out.push_str(&body);
                }
                i = j + 1;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    (out, false, used)
}

fn parse_num(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() {
        return Some(0);
    }
    if let Some(ch) = t.strip_prefix('\'').or_else(|| t.strip_prefix('"')) {
        return ch.chars().next().map(|c| c as i64);
    }
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return i64::from_str_radix(h, 16).ok();
    }
    t.parse().ok()
}

pub fn cat(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "nbsAEvTu", "");
    let (data, st) = inputs(ctx, &o.operands);
    let number = o.has('n') || o.has('b');
    let mut n = 0;
    for (_, d) in data {
        if !number && !o.has('E') && !o.has('s') {
            let _ = ctx.stdout.write_all(&d);
            continue;
        }
        let text = String::from_utf8_lossy(&d);
        let mut prev_blank = false;
        for (k, line) in text.split_inclusive('\n').enumerate() {
            let _ = k;
            let blank = line.trim_end_matches('\n').is_empty();
            if o.has('s') && blank && prev_blank {
                continue;
            }
            prev_blank = blank;
            let body = line.strip_suffix('\n');
            let (body, nl) = match body {
                Some(b) => (b, true),
                None => (line, false),
            };
            let mut s = String::new();
            if o.has('b') && blank {
            } else if number {
                n += 1;
                s.push_str(&format!("{:>6}\t", n));
            }
            s.push_str(body);
            if o.has('E') && nl {
                s.push('$');
            }
            if nl {
                s.push('\n');
            }
            let _ = ctx.stdout.write_all(s.as_bytes());
        }
    }
    st
}

fn head_tail_count(ctx: &CommandContext<'_>) -> (Vec<String>, Option<String>) {
    // Support the historic `-5` form.
    let mut args = Vec::new();
    let mut legacy = None;
    for a in ctx.args() {
        if a.len() > 1 && a.starts_with('-') && a[1..].chars().all(|c| c.is_ascii_digit()) && legacy.is_none() {
            legacy = Some(a[1..].to_string());
        } else {
            args.push(a.clone());
        }
    }
    (args, legacy)
}

pub fn head(ctx: &mut CommandContext<'_>) -> i32 {
    let (args, legacy) = head_tail_count(ctx);
    let o = match util::parse(&args, "qv", "nc") {
        Ok(o) => o,
        Err(e) => return ctx.usage(e),
    };
    let n_raw = o.value('n').map(|s| s.to_string()).or(legacy).unwrap_or_else(|| "10".into());
    let (neg, n) = match n_raw.strip_prefix('-') {
        Some(v) => (true, v.parse::<usize>().unwrap_or(0)),
        None => (false, n_raw.parse::<usize>().unwrap_or(10)),
    };
    // Stream stdin for the common `cmd | head` case so producers can stop early.
    if o.operands.is_empty() && o.value('c').is_none() && !neg {
        let mut count = 0;
        let mut buf = [0u8; 4096];
        let mut out = Vec::new();
        'outer: while count < n {
            let k = match ctx.stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(k) => k,
            };
            for &b in &buf[..k] {
                out.push(b);
                if b == b'\n' {
                    count += 1;
                    if count >= n {
                        break 'outer;
                    }
                }
            }
        }
        let _ = ctx.stdout.write_all(&out);
        return 0;
    }
    let (data, st) = inputs(ctx, &o.operands);
    let multi = data.len() > 1 && !o.has('q') || o.has('v');
    for (k, (name, d)) in data.iter().enumerate() {
        if multi {
            let _ = writeln!(ctx.stdout, "{}==> {} <==", if k > 0 { "\n" } else { "" }, name);
        }
        if let Some(c) = o.value('c') {
            let c: usize = c.parse().unwrap_or(0);
            let _ = ctx.stdout.write_all(&d[..c.min(d.len())]);
            continue;
        }
        let ls: Vec<&[u8]> = d.split_inclusive(|&b| b == b'\n').collect();
        let take = if neg { ls.len().saturating_sub(n) } else { n.min(ls.len()) };
        for l in &ls[..take] {
            let _ = ctx.stdout.write_all(l);
        }
    }
    st
}

pub fn tail(ctx: &mut CommandContext<'_>) -> i32 {
    let (args, legacy) = head_tail_count(ctx);
    let o = match util::parse(&args, "qvf", "nc") {
        Ok(o) => o,
        Err(e) => return ctx.usage(e),
    };
    let n_raw = o.value('n').map(|s| s.to_string()).or(legacy).unwrap_or_else(|| "10".into());
    let (from_start, n) = match n_raw.strip_prefix('+') {
        Some(v) => (true, v.parse::<usize>().unwrap_or(1)),
        None => (false, n_raw.trim_start_matches('-').parse::<usize>().unwrap_or(10)),
    };
    let (data, st) = inputs(ctx, &o.operands);
    let multi = data.len() > 1 && !o.has('q') || o.has('v');
    for (k, (name, d)) in data.iter().enumerate() {
        if multi {
            let _ = writeln!(ctx.stdout, "{}==> {} <==", if k > 0 { "\n" } else { "" }, name);
        }
        if let Some(c) = o.value('c') {
            let c: usize = c.trim_start_matches(['-', '+']).parse().unwrap_or(0);
            let _ = ctx.stdout.write_all(&d[d.len().saturating_sub(c)..]);
            continue;
        }
        let ls: Vec<&[u8]> = d.split_inclusive(|&b| b == b'\n').collect();
        let start = if from_start { n.saturating_sub(1).min(ls.len()) } else { ls.len().saturating_sub(n) };
        for l in &ls[start..] {
            let _ = ctx.stdout.write_all(l);
        }
    }
    st
}

pub fn wc(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "lwcmL", "");
    let any = o.has('l') || o.has('w') || o.has('c') || o.has('m') || o.has('L');
    let (data, st) = inputs(ctx, &o.operands);
    let mut tot = [0usize; 5];
    let mut rows = Vec::new();
    for (name, d) in &data {
        let s = String::from_utf8_lossy(d);
        let v = [
            d.iter().filter(|&&b| b == b'\n').count(),
            s.split_whitespace().count(),
            d.len(),
            s.chars().count(),
            s.lines().map(|l| l.chars().count()).max().unwrap_or(0),
        ];
        for k in 0..4 {
            tot[k] += v[k];
        }
        tot[4] = tot[4].max(v[4]);
        rows.push((name.clone(), v));
    }
    if data.len() > 1 {
        rows.push(("total".into(), tot));
    }
    let single = !o.operands.is_empty() || data.len() > 1;
    for (name, v) in rows {
        let mut cols = Vec::new();
        if !any || o.has('l') {
            cols.push(v[0]);
        }
        if !any || o.has('w') {
            cols.push(v[1]);
        }
        if o.has('m') {
            cols.push(v[3]);
        }
        if !any || o.has('c') {
            cols.push(v[2]);
        }
        if o.has('L') {
            cols.push(v[4]);
        }
        let mut line = if cols.len() == 1 && !single {
            cols[0].to_string()
        } else {
            cols.iter().map(|c| format!("{:>7}", c)).collect::<Vec<_>>().join(" ")
        };
        if single {
            line.push(' ');
            line.push_str(&name);
        }
        let _ = writeln!(ctx.stdout, "{}", line.trim_start());
    }
    st
}

fn sort_key(line: &str, key: Option<usize>, sep: Option<&str>) -> String {
    match key {
        None => line.to_string(),
        Some(k) => {
            let fields: Vec<&str> = match sep {
                Some(s) => line.split(s).collect(),
                None => line.split_whitespace().collect(),
            };
            fields.get(k.saturating_sub(1)..).map(|f| f.join(sep.unwrap_or(" "))).unwrap_or_default()
        }
    }
}

fn leading_num(s: &str) -> f64 {
    let t = s.trim_start();
    let end = t.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+')))).map(|(i, _)| i).unwrap_or(t.len());
    t[..end].parse().unwrap_or(0.0)
}

pub fn sort(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "rnufbhV", "kto");
    let (data, st) = inputs(ctx, &o.operands);
    let mut all: Vec<String> = data.iter().flat_map(|(_, d)| lines(d)).collect();
    let key: Option<usize> = o.value('k').and_then(|k| k.split([',', '.']).next()).and_then(|k| k.parse().ok());
    let sep = o.value('t');
    let fold = o.has('f');
    let numeric = o.has('n') || o.has('h') || o.has('V');
    all.sort_by(|a, b| {
        let (ka, kb) = (sort_key(a, key, sep), sort_key(b, key, sep));
        let ord = if numeric {
            leading_num(&ka).partial_cmp(&leading_num(&kb)).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.cmp(b))
        } else if fold {
            ka.to_lowercase().cmp(&kb.to_lowercase())
        } else if o.has('b') {
            ka.trim_start().cmp(kb.trim_start())
        } else {
            ka.cmp(&kb)
        };
        if o.has('r') {
            ord.reverse()
        } else {
            ord
        }
    });
    if o.has('u') {
        all.dedup_by(|a, b| if fold { a.to_lowercase() == b.to_lowercase() } else { a == b });
    }
    let mut out = String::new();
    for l in all {
        out.push_str(&l);
        out.push('\n');
    }
    if let Some(dest) = o.value('o') {
        return match ctx.path(dest).and_then(|p| ctx.fs.write(&p, out.as_bytes(), WriteMode::Truncate)) {
            Ok(()) => st,
            Err(e) => ctx.fail(e),
        };
    }
    let _ = ctx.stdout.write_all(out.as_bytes());
    st
}

pub fn uniq(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "cdui", "");
    let (data, st) = inputs(ctx, &o.operands[..o.operands.len().min(1)]);
    let all: Vec<String> = data.iter().flat_map(|(_, d)| lines(d)).collect();
    let mut groups: Vec<(String, usize)> = Vec::new();
    for l in all {
        let same = groups.last().map(|(p, _)| if o.has('i') { p.to_lowercase() == l.to_lowercase() } else { *p == l }).unwrap_or(false);
        if same {
            groups.last_mut().unwrap().1 += 1;
        } else {
            groups.push((l, 1));
        }
    }
    let mut out = String::new();
    for (l, n) in groups {
        if (o.has('d') && n < 2) || (o.has('u') && n > 1) {
            continue;
        }
        if o.has('c') {
            out.push_str(&format!("{:>7} {}\n", n, l));
        } else {
            out.push_str(&l);
            out.push('\n');
        }
    }
    let _ = ctx.stdout.write_all(out.as_bytes());
    st
}

fn parse_ranges(spec: &str) -> Option<Vec<(usize, usize)>> {
    let mut v = Vec::new();
    for part in spec.split(',') {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (if a.is_empty() { 1 } else { a.parse().ok()? }, if b.is_empty() { usize::MAX } else { b.parse().ok()? }),
            None => {
                let n = part.parse().ok()?;
                (n, n)
            }
        };
        if a == 0 {
            return None;
        }
        v.push((a, b));
    }
    Some(v)
}

pub fn cut(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "s", "dfcb");
    let delim = o.value('d').unwrap_or("\t").to_string();
    let (spec, chars) = match (o.value('f'), o.value('c').or(o.value('b'))) {
        (Some(f), _) => (f.to_string(), false),
        (None, Some(c)) => (c.to_string(), true),
        _ => return ctx.usage("you must specify a list of bytes, characters, or fields"),
    };
    let Some(ranges) = parse_ranges(&spec) else {
        return ctx.usage(format!("invalid list '{}'", spec));
    };
    let inr = |i: usize| ranges.iter().any(|&(a, b)| i >= a && i <= b);
    let (data, st) = inputs(ctx, &o.operands);
    let mut out = String::new();
    for (_, d) in data {
        for line in lines(&d) {
            if chars {
                out.extend(line.chars().enumerate().filter(|(i, _)| inr(i + 1)).map(|(_, c)| c));
            } else {
                if !line.contains(delim.as_str()) {
                    if !o.has('s') {
                        out.push_str(&line);
                        out.push('\n');
                    }
                    continue;
                }
                let picked: Vec<&str> = line.split(delim.as_str()).enumerate().filter(|(i, _)| inr(i + 1)).map(|(_, f)| f).collect();
                out.push_str(&picked.join(&delim));
            }
            out.push('\n');
        }
    }
    let _ = ctx.stdout.write_all(out.as_bytes());
    st
}

fn expand_set(s: &str) -> Vec<char> {
    let (s, _) = unescape(s);
    let mut out = Vec::new();
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '[' && i + 1 < c.len() && c[i + 1] == ':' {
            let rest: String = c[i..].iter().collect();
            if let Some(end) = rest.find(":]") {
                let class = &rest[2..end];
                let range: Vec<char> = match class {
                    "upper" => ('A'..='Z').collect(),
                    "lower" => ('a'..='z').collect(),
                    "digit" => ('0'..='9').collect(),
                    "alpha" => ('A'..='Z').chain('a'..='z').collect(),
                    "alnum" => ('0'..='9').chain('A'..='Z').chain('a'..='z').collect(),
                    "space" => vec![' ', '\t', '\n', '\r', '\x0b', '\x0c'],
                    "blank" => vec![' ', '\t'],
                    "punct" => (33u8..127).map(|b| b as char).filter(|c| c.is_ascii_punctuation()).collect(),
                    _ => vec![],
                };
                out.extend(range);
                i += end + 2;
                continue;
            }
        }
        if i + 2 < c.len() && c[i + 1] == '-' {
            let (a, b) = (c[i] as u32, c[i + 2] as u32);
            if a <= b {
                out.extend((a..=b).filter_map(char::from_u32));
            }
            i += 3;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

pub fn tr(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "dscC", "");
    if o.operands.is_empty() {
        return ctx.usage("missing operand");
    }
    let mut set1 = expand_set(&o.operands[0]);
    let set2 = o.operands.get(1).map(|s| expand_set(s)).unwrap_or_default();
    let complement = o.has('c') || o.has('C');
    let input = String::from_utf8_lossy(&ctx.read_stdin().unwrap_or_default()).into_owned();
    if complement {
        let excluded = set1.clone();
        set1 = input.chars().filter(|c| !excluded.contains(c)).collect();
    }
    let mut out = String::new();
    let mut last: Option<char> = None;
    let squeeze_set = if o.has('d') { set2.clone() } else if !set2.is_empty() { set2.clone() } else { set1.clone() };
    for ch in input.chars() {
        let mapped = if o.has('d') {
            if set1.contains(&ch) {
                continue;
            }
            ch
        } else if !set2.is_empty() {
            match set1.iter().position(|&c| c == ch) {
                Some(i) => *set2.get(i).or(set2.last()).unwrap(),
                None => ch,
            }
        } else {
            ch
        };
        if o.has('s') && Some(mapped) == last && squeeze_set.contains(&mapped) {
            continue;
        }
        out.push(mapped);
        last = Some(mapped);
    }
    let _ = ctx.stdout.write_all(out.as_bytes());
    0
}

pub fn tee(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "ai", "");
    let data = ctx.read_stdin().unwrap_or_default();
    let _ = ctx.stdout.write_all(&data);
    let mut st = 0;
    for f in &o.operands {
        let r = ctx.path(f).and_then(|p| ctx.fs.write(&p, &data, if o.has('a') { WriteMode::Append } else { WriteMode::Truncate }));
        if let Err(e) = r {
            ctx.fail(e);
            st = 1;
        }
    }
    st
}

pub fn seq(ctx: &mut CommandContext<'_>) -> i32 {
    let o = match util::parse(&ctx.args().iter().map(|a| if a.starts_with('-') && a[1..].parse::<f64>().is_ok() { format!("\u{0}{}", a) } else { a.clone() }).collect::<Vec<_>>(), "w", "sf") {
        Ok(o) => o,
        Err(e) => return ctx.usage(e),
    };
    let nums: Vec<f64> = match o.operands.iter().map(|s| s.trim_start_matches('\u{0}').parse::<f64>()).collect() {
        Ok(v) => v,
        Err(_) => return ctx.usage("invalid floating point argument"),
    };
    let (first, inc, last) = match nums.as_slice() {
        [l] => (1.0, 1.0, *l),
        [f, l] => (*f, 1.0, *l),
        [f, i, l] => (*f, *i, *l),
        _ => return ctx.usage("missing operand"),
    };
    if inc == 0.0 {
        return ctx.usage("increment must not be zero");
    }
    let sep = o.value('s').map(|s| unescape(s).0).unwrap_or_else(|| "\n".into());
    let integral = [first, inc, last].iter().all(|x| x.fract() == 0.0);
    let width = if o.has('w') { format!("{}", last as i64).len().max(format!("{}", first as i64).len()) } else { 0 };
    let mut out = Vec::new();
    let mut x = first;
    let mut count = 0u64;
    while (inc > 0.0 && x <= last + 1e-9) || (inc < 0.0 && x >= last - 1e-9) {
        out.push(if integral { format!("{:0w$}", x as i64, w = width) } else { format!("{}", (x * 1e9).round() / 1e9) });
        x = first + inc * (count + 1) as f64;
        count += 1;
        if count % 4096 == 0 && ctx.check().is_err() {
            return 130;
        }
    }
    if !out.is_empty() {
        let _ = write!(ctx.stdout, "{}\n", out.join(&sep));
    }
    0
}

pub fn rev(ctx: &mut CommandContext<'_>) -> i32 {
    let files = ctx.args().to_vec();
    let (data, st) = inputs(ctx, &files);
    for (_, d) in data {
        for l in lines(&d) {
            let _ = writeln!(ctx.stdout, "{}", l.chars().rev().collect::<String>());
        }
    }
    st
}

pub fn base64(ctx: &mut CommandContext<'_>) -> i32 {
    use base64::Engine;
    let o = opts!(ctx, "dwi", "");
    let (data, st) = inputs(ctx, &o.operands);
    let all: Vec<u8> = data.into_iter().flat_map(|(_, d)| d).collect();
    if o.has('d') {
        let clean: String = String::from_utf8_lossy(&all).chars().filter(|c| !c.is_whitespace()).collect();
        match base64::engine::general_purpose::STANDARD.decode(clean) {
            Ok(b) => {
                let _ = ctx.stdout.write_all(&b);
            }
            Err(e) => return ctx.fail(format!("invalid input: {}", e)),
        }
    } else {
        let s = base64::engine::general_purpose::STANDARD.encode(&all);
        let wrapped: Vec<String> = s.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
        let _ = writeln!(ctx.stdout, "{}", wrapped.join("\n"));
    }
    st
}

pub fn nl(ctx: &mut CommandContext<'_>) -> i32 {
    let files = ctx.args().to_vec();
    let (data, st) = inputs(ctx, &files);
    let mut n = 0;
    for (_, d) in data {
        for l in lines(&d) {
            if l.trim().is_empty() {
                let _ = writeln!(ctx.stdout);
            } else {
                n += 1;
                let _ = writeln!(ctx.stdout, "{:>6}\t{}", n, l);
            }
        }
    }
    st
}
