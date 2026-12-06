//! env, test/[, date, sleep.

use crate::util;
use jadebox_shell::{testexpr, CommandContext};

pub fn env(ctx: &mut CommandContext<'_>) -> i32 {
    let mut out = String::new();
    for (k, v) in ctx.env.iter() {
        out.push_str(&format!("{}={}\n", k, v));
    }
    let _ = ctx.stdout.write_all(out.as_bytes());
    0
}

fn run_test(ctx: &mut CommandContext<'_>, bracket: bool) -> i32 {
    let mut args = ctx.args().to_vec();
    if bracket {
        if args.last().map(|s| s.as_str()) != Some("]") {
            return ctx.usage("missing `]'");
        }
        args.pop();
    }
    match testexpr::eval_test(&args, ctx.cwd, ctx.fs) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => ctx.usage(e),
    }
}

pub fn test(ctx: &mut CommandContext<'_>) -> i32 {
    run_test(ctx, false)
}

pub fn bracket(ctx: &mut CommandContext<'_>) -> i32 {
    run_test(ctx, true)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `date [+FORMAT] [-d @EPOCH] [-u]` — always UTC; the time comes from the host clock.
pub fn date(ctx: &mut CommandContext<'_>) -> i32 {
    let o = match util::parse(ctx.args(), "uRI", "d") {
        Ok(o) => o,
        Err(e) => return ctx.usage(e),
    };
    let ms = match o.value('d') {
        Some(d) => match d.strip_prefix('@').and_then(|s| s.parse::<f64>().ok()) {
            Some(s) => (s * 1000.0) as u64,
            None => return ctx.usage(format!("invalid date '{}' (only @EPOCH is supported)", d)),
        },
        None => ctx.host.now_ms(),
    };
    let fmt = o.operands.iter().find_map(|a| a.strip_prefix('+')).map(|s| s.to_string()).unwrap_or_else(|| {
        if o.has('I') {
            "%Y-%m-%d".into()
        } else if o.has('R') {
            "%a, %d %b %Y %H:%M:%S +0000".into()
        } else {
            "%a %b %e %H:%M:%S UTC %Y".into()
        }
    });
    let (y, mo, d, h, mi, s, wd) = util::civil(ms);
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => out.push_str(&format!("{:04}", y)),
            Some('y') => out.push_str(&format!("{:02}", y.rem_euclid(100))),
            Some('m') => out.push_str(&format!("{:02}", mo)),
            Some('d') => out.push_str(&format!("{:02}", d)),
            Some('e') => out.push_str(&format!("{:>2}", d)),
            Some('H') => out.push_str(&format!("{:02}", h)),
            Some('M') => out.push_str(&format!("{:02}", mi)),
            Some('S') => out.push_str(&format!("{:02}", s)),
            Some('s') => out.push_str(&(ms / 1000).to_string()),
            Some('N') => out.push_str(&format!("{:09}", (ms % 1000) * 1_000_000)),
            Some('a') => out.push_str(DAYS[wd as usize]),
            Some('b') | Some('h') => out.push_str(MONTHS[(mo - 1) as usize]),
            Some('F') => out.push_str(&format!("{:04}-{:02}-{:02}", y, mo, d)),
            Some('T') => out.push_str(&format!("{:02}:{:02}:{:02}", h, mi, s)),
            Some('z') => out.push_str("+0000"),
            Some('Z') => out.push_str("UTC"),
            Some('%') => out.push('%'),
            Some(x) => {
                out.push('%');
                out.push(x);
            }
            None => out.push('%'),
        }
    }
    let _ = writeln!(ctx.stdout, "{}", out);
    0
}

/// `sleep SECONDS` — sleeps in small slices so cancellation can interrupt it.
pub fn sleep(ctx: &mut CommandContext<'_>) -> i32 {
    let mut total = 0.0;
    for a in ctx.args() {
        let (num, mult) = match a.chars().last() {
            Some('s') => (&a[..a.len() - 1], 1.0),
            Some('m') => (&a[..a.len() - 1], 60.0),
            Some('h') => (&a[..a.len() - 1], 3600.0),
            _ => (a.as_str(), 1.0),
        };
        match num.parse::<f64>() {
            Ok(v) if v >= 0.0 => total += v * mult,
            _ => return ctx.usage(format!("invalid time interval '{}'", a)),
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        let end = std::time::Instant::now() + std::time::Duration::from_secs_f64(total);
        while std::time::Instant::now() < end {
            if ctx.check().is_err() {
                return 130;
            }
            std::thread::sleep(std::time::Duration::from_millis(20).min(end.saturating_duration_since(std::time::Instant::now())));
        }
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    let _ = total;
    0
}
