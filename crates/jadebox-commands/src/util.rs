//! Small helpers shared by the command modules.

use jadebox_shell::CommandContext;

/// Parsed command line: short flags (with optional values), long flags and operands.
#[derive(Debug, Default)]
pub struct Opts {
    pub flags: Vec<(char, Option<String>)>,
    pub long: Vec<(String, Option<String>)>,
    pub operands: Vec<String>,
}

impl Opts {
    pub fn has(&self, c: char) -> bool {
        self.flags.iter().any(|(f, _)| *f == c)
    }
    pub fn value(&self, c: char) -> Option<&str> {
        self.flags.iter().rev().find(|(f, _)| *f == c).and_then(|(_, v)| v.as_deref())
    }
    pub fn values(&self, c: char) -> Vec<&str> {
        self.flags.iter().filter(|(f, _)| *f == c).filter_map(|(_, v)| v.as_deref()).collect()
    }
    pub fn has_long(&self, n: &str) -> bool {
        self.long.iter().any(|(f, _)| f == n)
    }
    pub fn long_value(&self, n: &str) -> Option<&str> {
        self.long.iter().rev().find(|(f, _)| f == n).and_then(|(_, v)| v.as_deref())
    }
}

/// getopt-style parsing. `valued` lists short flags that take a value; `allowed` lists all valid short flags.
/// Long options are accepted as `--name` or `--name=value`.
pub fn parse(args: &[String], allowed: &str, valued: &str) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            o.operands.extend(args[i + 1..].iter().cloned());
            break;
        }
        if let Some(l) = a.strip_prefix("--") {
            match l.split_once('=') {
                Some((n, v)) => o.long.push((n.into(), Some(v.into()))),
                None => o.long.push((l.into(), None)),
            }
        } else if a.starts_with('-') && a.len() > 1 {
            let chars: Vec<char> = a[1..].chars().collect();
            let mut k = 0;
            while k < chars.len() {
                let c = chars[k];
                if !allowed.contains(c) && !valued.contains(c) {
                    return Err(format!("invalid option -- '{}'", c));
                }
                if valued.contains(c) {
                    let rest: String = chars[k + 1..].iter().collect();
                    let v = if !rest.is_empty() {
                        rest
                    } else {
                        i += 1;
                        args.get(i).cloned().ok_or_else(|| format!("option requires an argument -- '{}'", c))?
                    };
                    o.flags.push((c, Some(v)));
                    break;
                }
                o.flags.push((c, None));
                k += 1;
            }
        } else {
            o.operands.push(a.clone());
        }
        i += 1;
    }
    Ok(o)
}

/// Read each operand file (or stdin for none / `-`). Errors are reported and skipped.
pub fn inputs(ctx: &mut CommandContext<'_>, files: &[String]) -> (Vec<(String, Vec<u8>)>, i32) {
    let mut out = Vec::new();
    let mut status = 0;
    if files.is_empty() {
        out.push(("-".to_string(), ctx.read_stdin().unwrap_or_default()));
        return (out, 0);
    }
    for f in files {
        if f == "-" {
            out.push((f.clone(), ctx.read_stdin().unwrap_or_default()));
            continue;
        }
        let r = ctx.path(f).and_then(|p| ctx.fs.read(&p));
        match r {
            Ok(b) => out.push((f.clone(), b)),
            Err(e) => {
                ctx.fail(e);
                status = 1;
            }
        }
    }
    (out, status)
}

/// Split bytes into lines, keeping whether the last line had a newline.
pub fn lines(data: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(data);
    let mut v: Vec<String> = s.split('\n').map(|l| l.to_string()).collect();
    if v.last().map(|l| l.is_empty()).unwrap_or(false) {
        v.pop();
    }
    v
}

/// Human-readable size (1K, 2.5M...).
pub fn human(n: u64) -> String {
    const U: [&str; 5] = ["", "K", "M", "G", "T"];
    let mut f = n as f64;
    let mut i = 0;
    while f >= 1024.0 && i < U.len() - 1 {
        f /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{}", n)
    } else if f < 10.0 {
        format!("{:.1}{}", f, U[i])
    } else {
        format!("{:.0}{}", f, U[i])
    }
}

/// Process C-style escapes (`\n`, `\t`, `\\`, `\0NNN`, `\xHH`). Returns (text, stop) where stop is set by `\c`.
pub fn unescape(s: &str) -> (String, bool) {
    let mut out = String::new();
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        if c[i] != '\\' || i + 1 >= c.len() {
            out.push(c[i]);
            i += 1;
            continue;
        }
        i += 1;
        match c[i] {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'v' => out.push('\x0b'),
            'e' => out.push('\x1b'),
            '\\' => out.push('\\'),
            'c' => return (out, true),
            '0' => {
                let mut v = 0u32;
                let mut k = 0;
                while k < 3 && i + 1 < c.len() && c[i + 1].is_digit(8) {
                    i += 1;
                    v = v * 8 + c[i].to_digit(8).unwrap();
                    k += 1;
                }
                out.push(char::from_u32(v).unwrap_or('\0'));
            }
            'x' => {
                let mut v = 0u32;
                let mut k = 0;
                while k < 2 && i + 1 < c.len() && c[i + 1].is_ascii_hexdigit() {
                    i += 1;
                    v = v * 16 + c[i].to_digit(16).unwrap();
                    k += 1;
                }
                out.push(char::from_u32(v).unwrap_or('\0'));
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
        i += 1;
    }
    (out, false)
}

/// Format epoch milliseconds as a UTC civil date-time (year, month, day, h, m, s, weekday 0=Sun).
pub fn civil(ms: u64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, m, s) = ((rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32);
    // Howard Hinnant's days_from_civil inverse.
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if mo <= 2 { y + 1 } else { y };
    let wd = ((days + 4).rem_euclid(7)) as u32;
    (y, mo, d, h, m, s, wd)
}
