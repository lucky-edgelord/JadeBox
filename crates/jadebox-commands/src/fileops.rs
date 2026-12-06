//! Filesystem commands.

use crate::util::{self, human};
use jadebox_shell::glob;
use jadebox_shell::CommandContext;
use jadebox_vfs::path::{file_name, join, parent};
use jadebox_vfs::{Metadata, WriteMode};

macro_rules! opts {
    ($ctx:expr, $allowed:expr, $valued:expr) => {
        match util::parse($ctx.args(), $allowed, $valued) {
            Ok(o) => o,
            Err(e) => return $ctx.usage(e),
        }
    };
}

macro_rules! path {
    ($ctx:expr, $p:expr) => {
        match $ctx.path($p) {
            Ok(p) => p,
            Err(e) => return $ctx.fail(e),
        }
    };
}

pub fn pwd(ctx: &mut CommandContext<'_>) -> i32 {
    let _ = writeln!(ctx.stdout, "{}", ctx.cwd);
    0
}

fn mode_string(m: &Metadata) -> String {
    let mut s = String::with_capacity(10);
    s.push(if m.is_dir() { 'd' } else { '-' });
    for shift in [6, 3, 0] {
        let b = (m.mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    s
}

fn fmt_time(ms: u64) -> String {
    let (y, mo, d, h, mi, _, _) = util::civil(ms);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", y, mo, d, h, mi)
}

pub fn ls(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "laA1RdhFt", "");
    let (long, all, almost, recursive, dir_only, hum, classify, by_time) =
        (o.has('l'), o.has('a'), o.has('A'), o.has('R'), o.has('d'), o.has('h'), o.has('F'), o.has('t'));
    let targets = if o.operands.is_empty() { vec![".".to_string()] } else { o.operands.clone() };
    let mut status = 0;
    let multi = targets.len() > 1 || recursive;
    let mut first = true;
    let mut queue: Vec<(String, String)> = Vec::new();
    for t in &targets {
        let p = path!(ctx, t);
        match ctx.fs.stat(&p) {
            Ok(m) if m.is_dir() && !dir_only => queue.push((t.clone(), p)),
            Ok(m) => {
                let line = entry_line(t, &m, long, hum, classify);
                let _ = writeln!(ctx.stdout, "{}", line);
            }
            Err(_) => {
                ctx.fail(format!("cannot access '{}': No such file or directory", t));
                status = 2;
            }
        }
    }
    while !queue.is_empty() {
        let (label, p) = queue.remove(0);
        let mut entries = match ctx.fs.list_dir(&p) {
            Ok(e) => e,
            Err(e) => {
                ctx.fail(e);
                status = 2;
                continue;
            }
        };
        if by_time {
            entries.sort_by(|a, b| b.metadata.modified_epoch_ms.cmp(&a.metadata.modified_epoch_ms));
        }
        if multi {
            if !first {
                let _ = writeln!(ctx.stdout);
            }
            let _ = writeln!(ctx.stdout, "{}:", label);
        }
        first = false;
        if long {
            let total: u64 = entries.iter().map(|e| e.metadata.size.div_ceil(1024)).sum();
            let _ = writeln!(ctx.stdout, "total {}", total);
        }
        if all {
            for n in [".", ".."] {
                let _ = writeln!(ctx.stdout, "{}", if long { format!("drwxr-xr-x 1 user user {:>8} {} {}", 0, fmt_time(0), n) } else { n.to_string() });
            }
        }
        let mut subdirs = Vec::new();
        for e in &entries {
            if e.name.starts_with('.') && !all && !almost {
                continue;
            }
            let _ = writeln!(ctx.stdout, "{}", entry_line(&e.name, &e.metadata, long, hum, classify));
            if recursive && e.metadata.is_dir() {
                subdirs.push((join_label(&label, &e.name), join(&p, &e.name)));
            }
        }
        for (i, s) in subdirs.into_iter().enumerate() {
            queue.insert(i, s);
        }
    }
    status
}

fn join_label(l: &str, n: &str) -> String {
    if l.ends_with('/') {
        format!("{}{}", l, n)
    } else {
        format!("{}/{}", l, n)
    }
}

fn entry_line(name: &str, m: &Metadata, long: bool, hum: bool, classify: bool) -> String {
    let suffix = if classify && m.is_dir() {
        "/"
    } else if classify && m.mode & 0o111 != 0 {
        "*"
    } else {
        ""
    };
    if long {
        let size = if hum { human(m.size) } else { m.size.to_string() };
        format!("{} 1 user user {:>8} {} {}{}", mode_string(m), size, fmt_time(m.modified_epoch_ms), name, suffix)
    } else {
        format!("{}{}", name, suffix)
    }
}

pub fn mkdir(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "pv", "m");
    if o.operands.is_empty() {
        return ctx.usage("missing operand");
    }
    let mut st = 0;
    for d in &o.operands {
        let p = path!(ctx, d);
        match ctx.fs.mkdir(&p, o.has('p')) {
            Ok(()) => {
                if let Some(m) = o.value('m').and_then(|m| u32::from_str_radix(m, 8).ok()) {
                    let _ = ctx.fs.chmod(&p, m);
                }
                if o.has('v') {
                    let _ = writeln!(ctx.stdout, "mkdir: created directory '{}'", d);
                }
            }
            Err(e) => {
                ctx.fail(format!("cannot create directory '{}': {}", d, e));
                st = 1;
            }
        }
    }
    st
}

pub fn rmdir(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "p", "");
    let mut st = 0;
    for d in &o.operands {
        let p = path!(ctx, d);
        match ctx.fs.stat(&p) {
            Ok(m) if m.is_dir() => {
                if let Err(e) = ctx.fs.remove(&p, false) {
                    ctx.fail(format!("failed to remove '{}': {}", d, e));
                    st = 1;
                }
            }
            Ok(_) => {
                ctx.fail(format!("failed to remove '{}': Not a directory", d));
                st = 1;
            }
            Err(e) => {
                ctx.fail(e);
                st = 1;
            }
        }
    }
    st
}

pub fn rm(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "rRfvid", "");
    let (rec, force) = (o.has('r') || o.has('R'), o.has('f'));
    if o.operands.is_empty() && !force {
        return ctx.usage("missing operand");
    }
    let mut st = 0;
    for f in &o.operands {
        let p = path!(ctx, f);
        if p == "/" || ctx.fs.is_mount_root(&p) {
            ctx.fail(format!("refusing to remove '{}': mount point", f));
            st = 1;
            continue;
        }
        match ctx.fs.stat(&p) {
            Err(_) if force => {}
            Err(_) => {
                ctx.fail(format!("cannot remove '{}': No such file or directory", f));
                st = 1;
            }
            Ok(m) if m.is_dir() && !rec && !o.has('d') => {
                ctx.fail(format!("cannot remove '{}': Is a directory", f));
                st = 1;
            }
            Ok(_) => match ctx.fs.remove(&p, rec) {
                Ok(()) => {
                    if o.has('v') {
                        let _ = writeln!(ctx.stdout, "removed '{}'", f);
                    }
                }
                Err(e) => {
                    ctx.fail(format!("cannot remove '{}': {}", f, e));
                    st = 1;
                }
            },
        }
    }
    st
}

fn copy_tree(ctx: &mut CommandContext<'_>, src: &str, dst: &str) -> Result<(), String> {
    let m = ctx.fs.stat(src).map_err(|e| e.to_string())?;
    if m.is_dir() {
        if jadebox_vfs::path::is_within(dst, src) {
            return Err(format!("cannot copy a directory, '{}', into itself", src));
        }
        ctx.fs.mkdir(dst, true).map_err(|e| e.to_string())?;
        for e in ctx.fs.list_dir(src).map_err(|e| e.to_string())? {
            copy_tree(ctx, &join(src, &e.name), &join(dst, &e.name))?;
        }
        Ok(())
    } else {
        let data = ctx.fs.read(src).map_err(|e| e.to_string())?;
        ctx.fs.write(dst, &data, WriteMode::Truncate).map_err(|e| e.to_string())?;
        let _ = ctx.fs.chmod(dst, m.mode);
        Ok(())
    }
}

fn transfer(ctx: &mut CommandContext<'_>, mv: bool) -> i32 {
    let o = if mv { opts!(ctx, "fvnT", "") } else { opts!(ctx, "rRfvanpT", "") };
    if o.operands.len() < 2 {
        return ctx.usage("missing file operand");
    }
    let (srcs, dst) = o.operands.split_at(o.operands.len() - 1);
    let dst_p = path!(ctx, &dst[0]);
    let dst_is_dir = ctx.fs.stat(&dst_p).map(|m| m.is_dir()).unwrap_or(false) && !o.has('T');
    if srcs.len() > 1 && !dst_is_dir {
        return ctx.fail(format!("target '{}' is not a directory", dst[0]));
    }
    let rec = o.has('r') || o.has('R') || o.has('a');
    let mut st = 0;
    for s in srcs {
        let sp = path!(ctx, s);
        let target = if dst_is_dir { join(&dst_p, file_name(&sp)) } else { dst_p.clone() };
        if o.has('n') && ctx.fs.exists(&target) {
            continue;
        }
        let meta = match ctx.fs.stat(&sp) {
            Ok(m) => m,
            Err(_) => {
                ctx.fail(format!("cannot stat '{}': No such file or directory", s));
                st = 1;
                continue;
            }
        };
        let r = if mv {
            match ctx.fs.rename(&sp, &target) {
                Ok(()) => Ok(()),
                Err(jadebox_vfs::VfsError::CrossDevice(_)) | Err(jadebox_vfs::VfsError::AlreadyExists(_)) => {
                    if ctx.fs.stat(&target).map(|m| m.is_dir()).unwrap_or(false) && meta.is_file() {
                        Err(format!("cannot overwrite directory '{}'", target))
                    } else {
                        copy_tree(ctx, &sp, &target).and_then(|_| ctx.fs.remove(&sp, true).map_err(|e| e.to_string()))
                    }
                }
                Err(e) => Err(e.to_string()),
            }
        } else if meta.is_dir() && !rec {
            Err(format!("-r not specified; omitting directory '{}'", s))
        } else {
            copy_tree(ctx, &sp, &target)
        };
        match r {
            Ok(()) => {
                if o.has('v') {
                    let _ = writeln!(ctx.stdout, "'{}' -> '{}'", s, target);
                }
            }
            Err(e) => {
                ctx.fail(e);
                st = 1;
            }
        }
    }
    st
}

pub fn cp(ctx: &mut CommandContext<'_>) -> i32 {
    transfer(ctx, false)
}

pub fn mv(ctx: &mut CommandContext<'_>) -> i32 {
    transfer(ctx, true)
}

pub fn touch(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "cam", "dt");
    let mut st = 0;
    for f in &o.operands {
        let p = path!(ctx, f);
        let r = match ctx.fs.read(&p) {
            Ok(d) => ctx.fs.write(&p, &d, WriteMode::Truncate),
            Err(_) if o.has('c') => Ok(()),
            Err(_) => ctx.fs.write(&p, b"", WriteMode::Append),
        };
        if let Err(e) = r {
            ctx.fail(format!("cannot touch '{}': {}", f, e));
            st = 1;
        }
    }
    st
}

pub fn chmod(ctx: &mut CommandContext<'_>) -> i32 {
    let a = ctx.args().to_vec();
    let a: Vec<String> = a.into_iter().filter(|x| x != "-R" && x != "-v").collect();
    if a.len() < 2 {
        return ctx.usage("missing operand");
    }
    let mut st = 0;
    for f in &a[1..] {
        let p = path!(ctx, f);
        let cur = match ctx.fs.stat(&p) {
            Ok(m) => m.mode,
            Err(e) => {
                ctx.fail(e);
                st = 1;
                continue;
            }
        };
        let mode = match parse_mode(&a[0], cur) {
            Some(m) => m,
            None => return ctx.usage(format!("invalid mode: '{}'", a[0])),
        };
        if let Err(e) = ctx.fs.chmod(&p, mode) {
            ctx.fail(e);
            st = 1;
        }
    }
    st
}

/// Octal or symbolic (`u+x`, `go-w`, `a=r`, `+x`) modes.
fn parse_mode(s: &str, cur: u32) -> Option<u32> {
    if let Ok(m) = u32::from_str_radix(s, 8) {
        return Some(m);
    }
    let mut mode = cur;
    for clause in s.split(',') {
        let idx = clause.find(['+', '-', '='])?;
        let (who, rest) = clause.split_at(idx);
        let op = rest.chars().next()?;
        let mut perm = 0;
        for c in rest[1..].chars() {
            perm |= match c {
                'r' => 4,
                'w' => 2,
                'x' => 1,
                _ => return None,
            };
        }
        let who = if who.is_empty() { "a" } else { who };
        let mut mask = 0;
        for c in who.chars() {
            mask |= match c {
                'u' => perm << 6,
                'g' => perm << 3,
                'o' => perm,
                'a' => perm << 6 | perm << 3 | perm,
                _ => return None,
            };
        }
        let full: u32 = who.chars().map(|c| match c {
            'u' => 0o700,
            'g' => 0o070,
            'o' => 0o007,
            _ => 0o777,
        }).fold(0, |a, b| a | b);
        mode = match op {
            '+' => mode | mask,
            '-' => mode & !mask,
            _ => (mode & !full) | mask,
        };
    }
    Some(mode)
}

pub fn stat(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "", "c");
    let mut st = 0;
    for f in &o.operands {
        let p = path!(ctx, f);
        match ctx.fs.stat(&p) {
            Ok(m) => {
                if let Some(fmt) = o.value('c') {
                    let mut out = String::new();
                    let mut chars = fmt.chars();
                    while let Some(c) = chars.next() {
                        if c != '%' {
                            out.push(c);
                            continue;
                        }
                        match chars.next() {
                            Some('s') => out.push_str(&m.size.to_string()),
                            Some('n') => out.push_str(f),
                            Some('a') => out.push_str(&format!("{:o}", m.mode)),
                            Some('A') => out.push_str(&mode_string(&m)),
                            Some('F') => out.push_str(if m.is_dir() { "directory" } else { "regular file" }),
                            Some('Y') => out.push_str(&(m.modified_epoch_ms / 1000).to_string()),
                            Some('%') => out.push('%'),
                            Some(x) => {
                                out.push('%');
                                out.push(x);
                            }
                            None => out.push('%'),
                        }
                    }
                    let _ = writeln!(ctx.stdout, "{}", out);
                } else {
                    let _ = writeln!(
                        ctx.stdout,
                        "  File: {}\n  Size: {}\t{}\nAccess: ({:04o}/{})\nModify: {}",
                        f,
                        m.size,
                        if m.is_dir() { "directory" } else { "regular file" },
                        m.mode,
                        mode_string(&m),
                        fmt_time(m.modified_epoch_ms)
                    );
                }
            }
            Err(e) => {
                ctx.fail(format!("cannot stat '{}': {}", f, e));
                st = 1;
            }
        }
    }
    st
}

pub fn find(ctx: &mut CommandContext<'_>) -> i32 {
    // find [paths...] [-name P] [-iname P] [-path P] [-type f|d] [-maxdepth N] [-mindepth N] [-size +N[kMG]] [-empty] [-not/!]
    let args = ctx.args().to_vec();
    let mut roots = Vec::new();
    let mut i = 0;
    while i < args.len() && !args[i].starts_with('-') && args[i] != "!" && args[i] != "(" {
        roots.push(args[i].clone());
        i += 1;
    }
    if roots.is_empty() {
        roots.push(".".into());
    }
    #[derive(Clone)]
    enum T {
        Name(Vec<glob::PatChar>, bool),
        Path(Vec<glob::PatChar>),
        Type(char),
        Empty,
        Size(char, u64),
        Not(Box<T>),
    }
    let mut tests = Vec::new();
    let (mut maxd, mut mind) = (usize::MAX, 0usize);
    let mut negate = false;
    while i < args.len() {
        let a = args[i].as_str();
        let val = args.get(i + 1).cloned();
        let t = match a {
            "!" | "-not" => {
                negate = true;
                i += 1;
                continue;
            }
            "-name" | "-iname" => {
                let v = val.ok_or("-name needs an argument");
                match v {
                    Ok(v) => {
                        i += 1;
                        let ci = a == "-iname";
                        Some(T::Name(glob::active(&if ci { v.to_lowercase() } else { v }), ci))
                    }
                    Err(e) => return ctx.usage(e),
                }
            }
            "-path" | "-wholename" => match val {
                Some(v) => {
                    i += 1;
                    Some(T::Path(glob::active(&v)))
                }
                None => return ctx.usage("-path needs an argument"),
            },
            "-type" => match val.as_deref() {
                Some("f") | Some("d") => {
                    i += 1;
                    Some(T::Type(val.unwrap().chars().next().unwrap()))
                }
                _ => return ctx.usage("-type needs f or d"),
            },
            "-maxdepth" | "-mindepth" => match val.and_then(|v| v.parse::<usize>().ok()) {
                Some(n) => {
                    i += 1;
                    if a == "-maxdepth" {
                        maxd = n
                    } else {
                        mind = n
                    }
                    None
                }
                None => return ctx.usage(format!("{} needs a number", a)),
            },
            "-empty" => Some(T::Empty),
            "-size" => match val {
                Some(v) => {
                    i += 1;
                    let (cmp, rest) = match v.chars().next() {
                        Some(c @ ('+' | '-')) => (c, &v[1..]),
                        _ => ('=', v.as_str()),
                    };
                    let (num, unit) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len()));
                    let mult = match unit {
                        "" | "c" => 1,
                        "k" => 1024,
                        "M" => 1 << 20,
                        "G" => 1 << 30,
                        _ => return ctx.usage(format!("invalid -size '{}'", v)),
                    };
                    Some(T::Size(cmp, num.parse::<u64>().unwrap_or(0) * mult))
                }
                None => return ctx.usage("-size needs an argument"),
            },
            "-print" | "-a" | "-and" => None,
            _ => return ctx.usage(format!("unknown predicate '{}'", a)),
        };
        if let Some(t) = t {
            tests.push(if negate { T::Not(Box::new(t)) } else { t });
            negate = false;
        }
        i += 1;
    }
    fn eval(t: &T, shown: &str, m: &Metadata, is_empty: bool) -> bool {
        match t {
            T::Name(p, ci) => {
                let n = file_name(shown.trim_end_matches('/'));
                let n = if n.is_empty() { shown } else { n };
                glob::matches(p, &if *ci { n.to_lowercase() } else { n.to_string() })
            }
            T::Path(p) => glob::matches(p, shown),
            T::Type(c) => (*c == 'd') == m.is_dir(),
            T::Empty => is_empty,
            T::Size(c, n) => match c {
                '+' => m.size > *n,
                '-' => m.size < *n,
                _ => m.size == *n,
            },
            T::Not(x) => !eval(x, shown, m, is_empty),
        }
    }
    let mut st = 0;
    for r in roots {
        let p = path!(ctx, &r);
        let mut stack = vec![(r.clone(), p, 0usize)];
        while let Some((shown, abs, depth)) = stack.pop() {
            if ctx.check().is_err() {
                return 130;
            }
            let m = match ctx.fs.stat(&abs) {
                Ok(m) => m,
                Err(e) => {
                    ctx.fail(e);
                    st = 1;
                    continue;
                }
            };
            let children = if m.is_dir() { ctx.fs.list_dir(&abs).unwrap_or_default() } else { Vec::new() };
            let is_empty = if m.is_dir() { children.is_empty() } else { m.size == 0 };
            if depth >= mind && tests.iter().all(|t| eval(t, &shown, &m, is_empty)) {
                let _ = writeln!(ctx.stdout, "{}", shown);
            }
            if m.is_dir() && depth < maxd {
                for e in children.iter().rev() {
                    stack.push((join_label(&shown, &e.name), join(&abs, &e.name), depth + 1));
                }
            }
        }
    }
    st
}

pub fn du(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "shac", "d");
    let targets = if o.operands.is_empty() { vec![".".to_string()] } else { o.operands.clone() };
    let fmt = |n: u64| if o.has('h') { human(n) } else { n.div_ceil(1024).to_string() };
    let maxd: Option<usize> = o.value('d').and_then(|d| d.parse().ok());
    let mut grand = 0;
    fn walk(ctx: &mut CommandContext<'_>, abs: &str, shown: &str, depth: usize, out: &mut Vec<(String, u64, usize)>, all: bool) -> u64 {
        let m = match ctx.fs.stat(abs) {
            Ok(m) => m,
            Err(_) => return 0,
        };
        if !m.is_dir() {
            if all {
                out.push((shown.to_string(), m.size, depth));
            }
            return m.size;
        }
        let mut total = 0;
        for e in ctx.fs.list_dir(abs).unwrap_or_default() {
            total += walk(ctx, &join(abs, &e.name), &join_label(shown, &e.name), depth + 1, out, all);
        }
        out.push((shown.to_string(), total, depth));
        total
    }
    for t in &targets {
        let p = path!(ctx, t);
        let mut rows = Vec::new();
        let total = walk(ctx, &p, t, 0, &mut rows, o.has('a'));
        grand += total;
        if o.has('s') {
            let _ = writeln!(ctx.stdout, "{}\t{}", fmt(total), t);
        } else {
            for (n, s, d) in rows {
                if maxd.map(|m| d <= m).unwrap_or(true) {
                    let _ = writeln!(ctx.stdout, "{}\t{}", fmt(s), n);
                }
            }
        }
    }
    if o.has('c') {
        let _ = writeln!(ctx.stdout, "{}\ttotal", fmt(grand));
    }
    0
}

pub fn df(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "h", "");
    let _ = writeln!(ctx.stdout, "{:<16} {:<8} {:>10} {:>8} {:>8}  {}", "Mount", "Type", "Used", "Files", "Dirs", "Flags");
    for m in ctx.fs.mounts() {
        let used = if o.has('h') { human(m.usage.bytes) } else { m.usage.bytes.to_string() };
        let flags = format!("{}{}{}", m.pool, if m.read_only { ",ro" } else { "" }, if m.dirty { ",dirty" } else { "" });
        let _ = writeln!(ctx.stdout, "{:<16} {:<8} {:>10} {:>8} {:>8}  {}", m.path, m.kind, used, m.usage.files, m.usage.dirs, flags);
    }
    0
}

pub fn basename(ctx: &mut CommandContext<'_>) -> i32 {
    let a = ctx.args().to_vec();
    if a.is_empty() {
        return ctx.usage("missing operand");
    }
    let trimmed = a[0].trim_end_matches('/');
    let mut b = if trimmed.is_empty() { "/".to_string() } else { file_name(trimmed).to_string() };
    if let Some(suf) = a.get(1) {
        if b != *suf {
            if let Some(s) = b.strip_suffix(suf.as_str()) {
                b = s.to_string();
            }
        }
    }
    let _ = writeln!(ctx.stdout, "{}", b);
    0
}

pub fn dirname(ctx: &mut CommandContext<'_>) -> i32 {
    let a = ctx.args().to_vec();
    if a.is_empty() {
        return ctx.usage("missing operand");
    }
    for p in a {
        let t = p.trim_end_matches('/');
        let d = if t.is_empty() {
            "/".to_string()
        } else if !t.contains('/') {
            ".".to_string()
        } else {
            let d = parent(t).to_string();
            if t.starts_with('/') || d != "/" {
                d
            } else {
                ".".into()
            }
        };
        let _ = writeln!(ctx.stdout, "{}", d);
    }
    0
}

pub fn realpath(ctx: &mut CommandContext<'_>) -> i32 {
    let o = opts!(ctx, "emsq", "");
    let mut st = 0;
    for f in &o.operands {
        let p = path!(ctx, f);
        if o.has('e') && !ctx.fs.exists(&p) {
            ctx.fail(format!("{}: No such file or directory", f));
            st = 1;
            continue;
        }
        let _ = writeln!(ctx.stdout, "{}", p);
    }
    st
}
