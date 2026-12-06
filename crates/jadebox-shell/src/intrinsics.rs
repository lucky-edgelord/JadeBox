//! Language intrinsics: the few commands that must change the shell's own
//! state (variables, working directory, control flow), so they cannot be
//! isolated plugins. Each can be disabled in the config.

use crate::interp::{shell_quote, Ctl, Exec, Shell};
use crate::io::{InRef, Io};
use jadebox_vfs::Vfs;
use std::io::{Read, Write};

/// Every intrinsic with a one-line description.
pub const NAMES: &[(&str, &str)] = &[
    (":", "do nothing, succeed"),
    ("true", "succeed"),
    ("false", "fail"),
    ("cd", "change the working directory"),
    ("export", "mark variables for the environment of commands"),
    ("unset", "remove variables or functions"),
    ("set", "set shell options (-e -u -x -f, -o pipefail) and positional parameters"),
    ("shift", "shift positional parameters"),
    ("exit", "end the current call with a status"),
    ("return", "return from a function"),
    ("break", "leave a loop"),
    ("continue", "next loop iteration"),
    ("local", "declare function-local variables"),
    ("readonly", "make variables read-only"),
    ("declare", "set variables and attributes (-x export, -r readonly)"),
    ("read", "read a line from stdin into variables (POSIX read)"),
    ("eval", "run arguments as shell code"),
    ("source", "run a script file from the VFS in this shell"),
    (".", "same as source"),
    ("let", "evaluate arithmetic expressions"),
    ("command", "run a command bypassing functions; -v to look one up"),
    ("type", "describe how a name would be interpreted"),
    ("help", "list available commands or show a command's usage"),
    ("trap", "run code when the call ends (EXIT only)"),
    ("wait", "no-op (JadeBox runs background jobs synchronously)"),
];

fn err(io: &Io, msg: impl std::fmt::Display) {
    let _ = writeln!(&io.stderr, "jadebox: {}", msg);
}

fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(x) if x.is_ascii_alphabetic() || x == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

pub fn run(sh: &mut Shell, argv: &[String], io: &Io) -> Exec {
    let args = &argv[1..];
    match argv[0].as_str() {
        ":" | "true" | "wait" => Ok(0),
        "false" => Ok(1),
        "cd" => cd(sh, args, io),
        "export" | "readonly" | "declare" | "typeset" => declare(sh, &argv[0], args, io),
        "unset" => {
            let mut funcs = false;
            let mut st = 0;
            for a in args {
                match a.as_str() {
                    "-f" => funcs = true,
                    "-v" => funcs = false,
                    n => {
                        if funcs {
                            sh.functions.remove(n);
                        } else if let Err(m) = sh.unset_var(n) {
                            err(io, m);
                            st = 1;
                        }
                    }
                }
            }
            Ok(st)
        }
        "set" => set(sh, args, io),
        "shift" => {
            let n: usize = match args.first().map(|a| a.parse()) {
                None => 1,
                Some(Ok(n)) => n,
                Some(Err(_)) => {
                    err(io, format!("shift: {}: numeric argument required", args[0]));
                    return Ok(1);
                }
            };
            if n > sh.positional.len() {
                return Ok(1);
            }
            sh.positional.drain(..n);
            Ok(0)
        }
        "exit" | "return" => {
            let code = match args.first() {
                None => sh.last_status,
                Some(a) => match a.parse::<i64>() {
                    Ok(n) => (n & 0xff) as i32,
                    Err(_) => {
                        err(io, format!("{}: {}: numeric argument required", argv[0], a));
                        2
                    }
                },
            };
            if argv[0] == "exit" {
                Err(Ctl::Exit(code))
            } else {
                Err(Ctl::Return(code))
            }
        }
        "break" | "continue" => {
            let n = args.first().and_then(|a| a.parse::<u32>().ok()).unwrap_or(1).max(1);
            Err(if argv[0] == "break" { Ctl::Break(n) } else { Ctl::Continue(n) })
        }
        "local" => {
            if sh.locals.is_empty() {
                err(io, "local: can only be used in a function");
                return Ok(1);
            }
            for a in args.iter().filter(|a| !a.starts_with('-')) {
                let (n, v) = match a.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (a.as_str(), None),
                };
                if !is_name(n) {
                    err(io, format!("local: `{}`: not a valid identifier", a));
                    return Ok(1);
                }
                sh.make_local(n).ok();
                let val = v.map(|s| s.to_string()).unwrap_or_default();
                if v.is_some() || sh.get_var(n).is_none() {
                    sh.vars.insert(n.into(), Default::default());
                    let _ = sh.set_var(n, &val);
                }
            }
            Ok(0)
        }
        "read" => read(sh, args, io),
        "eval" => {
            let src = args.join(" ");
            sh.run_nested(&src, io)
        }
        "source" | "." => {
            let Some(file) = args.first() else {
                err(io, format!("{}: filename argument required", argv[0]));
                return Ok(2);
            };
            let path = match sh.resolve_path(file) {
                Ok(p) => p,
                Err(m) => {
                    err(io, m);
                    return Ok(1);
                }
            };
            let src = match sh.rt.fs.read(&path) {
                Ok(b) => String::from_utf8_lossy(&b).into_owned(),
                Err(e) => {
                    err(io, format!("{}: {}", argv[0], e));
                    return Ok(1);
                }
            };
            let saved = if args.len() > 1 { Some(std::mem::replace(&mut sh.positional, args[1..].to_vec())) } else { None };
            let r = sh.run_nested(&src, io);
            if let Some(p) = saved {
                sh.positional = p;
            }
            match r {
                Err(Ctl::Return(s)) => Ok(s),
                other => other,
            }
        }
        "let" => {
            let mut last = 0;
            for a in args {
                last = sh.arith(a, io)?;
            }
            Ok(if last != 0 { 0 } else { 1 })
        }
        "command" => command(sh, args, io),
        "type" => {
            let mut st = 0;
            for a in args {
                match lookup(sh, a) {
                    Some(kind) => {
                        let _ = writeln!(&io.stdout, "{} is {}", a, kind);
                    }
                    None => {
                        err(io, format!("type: {}: not found", a));
                        st = 1;
                    }
                }
            }
            Ok(st)
        }
        "help" => help(sh, args, io),
        "trap" => {
            match args {
                [] => {
                    if let Some(t) = &sh.exit_trap {
                        let _ = writeln!(&io.stdout, "trap -- {} EXIT", shell_quote(t));
                    }
                }
                [code, sigs @ ..] => {
                    if sigs.iter().any(|s| s == "EXIT" || s == "0") {
                        sh.exit_trap = if code == "-" || code.is_empty() { None } else { Some(code.clone()) };
                    }
                }
            }
            Ok(0)
        }
        other => {
            err(io, format!("{}: unknown intrinsic", other));
            Ok(127)
        }
    }
}

/// How a name resolves: function, intrinsic, or plugin.
pub fn lookup(sh: &Shell, name: &str) -> Option<String> {
    if sh.functions.contains_key(name) {
        return Some("a shell function".into());
    }
    if sh.rt.intrinsics.read().unwrap().contains(name) {
        return Some("a shell intrinsic".into());
    }
    sh.rt.registry.read().unwrap().get(name).map(|e| format!("a plugin command ({})", e.source))
}

fn cd(sh: &mut Shell, args: &[String], io: &Io) -> Exec {
    let target = match args.iter().find(|a| !(a.starts_with('-') && a.len() > 1)) {
        None => sh.get_var("HOME").unwrap_or_else(|| "/".into()),
        Some(a) if a == "-" => match sh.get_var("OLDPWD") {
            Some(p) => {
                let _ = writeln!(&io.stdout, "{}", p);
                p
            }
            None => {
                err(io, "cd: OLDPWD not set");
                return Ok(1);
            }
        },
        Some(a) => a.clone(),
    };
    let p = match sh.resolve_path(&target) {
        Ok(p) => p,
        Err(m) => {
            err(io, format!("cd: {}", m));
            return Ok(1);
        }
    };
    match sh.rt.fs.stat(&p) {
        Ok(m) if m.is_dir() => {
            let old = sh.cwd.clone();
            sh.cwd = p.clone();
            sh.set_exported("OLDPWD", &old);
            sh.set_exported("PWD", &p);
            Ok(0)
        }
        Ok(_) => {
            err(io, format!("cd: {}: Not a directory", target));
            Ok(1)
        }
        Err(_) => {
            err(io, format!("cd: {}: No such file or directory", target));
            Ok(1)
        }
    }
}

fn declare(sh: &mut Shell, cmd: &str, args: &[String], io: &Io) -> Exec {
    let mut export = cmd == "export";
    let mut readonly = cmd == "readonly";
    let mut unexport = false;
    let mut print = false;
    let mut names = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 && names.is_empty() {
            for c in a[1..].chars() {
                match c {
                    'x' => export = true,
                    'r' => readonly = true,
                    'n' => unexport = true,
                    'p' => print = true,
                    'i' | 'g' | 'l' | 'u' | 't' | 'f' | 'F' => {}
                    'a' | 'A' => {
                        err(io, format!("{}: arrays are not supported", cmd));
                        return Ok(2);
                    }
                    _ => {
                        err(io, format!("{}: -{}: invalid option", cmd, c));
                        return Ok(2);
                    }
                }
            }
        } else {
            names.push(a.clone());
        }
    }
    if names.is_empty() || print {
        let mut vars: Vec<_> = sh.vars.iter().filter(|(_, v)| (!export || v.exported) && (!readonly || v.readonly)).collect();
        vars.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in vars {
            let kw = if cmd == "export" { "export" } else if cmd == "readonly" { "readonly" } else { "declare" };
            let _ = writeln!(&io.stdout, "{} {}={}", kw, k, shell_quote(&v.value));
        }
        return Ok(0);
    }
    let mut st = 0;
    for a in names {
        let (n, v) = match a.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (a.clone(), None),
        };
        if !is_name(&n) {
            err(io, format!("{}: `{}`: not a valid identifier", cmd, a));
            st = 1;
            continue;
        }
        if let Some(v) = &v {
            if let Err(m) = sh.set_var(&n, v) {
                err(io, m);
                st = 1;
                continue;
            }
        } else if !sh.vars.contains_key(&n) {
            sh.vars.insert(n.clone(), Default::default());
        }
        let var = sh.vars.get_mut(&n).unwrap();
        if export {
            var.exported = true;
        }
        if unexport {
            var.exported = false;
        }
        if readonly {
            var.readonly = true;
        }
    }
    Ok(st)
}

fn set(sh: &mut Shell, args: &[String], io: &Io) -> Exec {
    if args.is_empty() {
        let mut vars: Vec<_> = sh.vars.iter().collect();
        vars.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in vars {
            let _ = writeln!(&io.stdout, "{}={}", k, shell_quote(&v.value));
        }
        return Ok(0);
    }
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            sh.positional = args[i + 1..].to_vec();
            return Ok(0);
        }
        let (on, flags) = match a.chars().next() {
            Some('-') => (true, &a[1..]),
            Some('+') => (false, &a[1..]),
            _ => {
                sh.positional = args[i..].to_vec();
                return Ok(0);
            }
        };
        if flags == "o" {
            i += 1;
            let Some(opt) = args.get(i) else {
                let o = &sh.opts;
                for (n, v) in [("errexit", o.errexit), ("nounset", o.nounset), ("xtrace", o.xtrace), ("pipefail", o.pipefail), ("noglob", o.noglob)] {
                    let _ = writeln!(&io.stdout, "{:<15} {}", n, if v { "on" } else { "off" });
                }
                return Ok(0);
            };
            match opt.as_str() {
                "errexit" => sh.opts.errexit = on,
                "nounset" => sh.opts.nounset = on,
                "xtrace" => sh.opts.xtrace = on,
                "pipefail" => sh.opts.pipefail = on,
                "noglob" => sh.opts.noglob = on,
                "posix" | "noclobber" | "monitor" | "emacs" | "vi" | "braceexpand" | "hashall" | "interactive-comments" => {}
                o => {
                    err(io, format!("set: {}: invalid option name", o));
                    return Ok(2);
                }
            }
        } else {
            for c in flags.chars() {
                match c {
                    'e' => sh.opts.errexit = on,
                    'u' => sh.opts.nounset = on,
                    'x' => sh.opts.xtrace = on,
                    'f' => sh.opts.noglob = on,
                    'h' | 'B' | 'C' | 'm' | 'b' | 'v' | 'H' | 'T' | 'E' | 'P' => {}
                    _ => {
                        err(io, format!("set: -{}: invalid option", c));
                        return Ok(2);
                    }
                }
            }
        }
        i += 1;
    }
    Ok(0)
}

fn read(sh: &mut Shell, args: &[String], io: &Io) -> Exec {
    let mut raw = false;
    let mut delim = b'\n';
    let mut nchars: Option<usize> = None;
    let mut names = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-r" => raw = true,
            "-s" => {}
            "-p" | "-t" | "-u" => i += 1,
            "-d" => {
                i += 1;
                delim = args.get(i).and_then(|s| s.bytes().next()).unwrap_or(0);
            }
            "-n" | "-N" => {
                i += 1;
                nchars = args.get(i).and_then(|s| s.parse().ok());
            }
            "-a" => {
                err(io, "read: arrays are not supported");
                return Ok(2);
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                // Combined flags like -rs.
                for c in a[1..].chars() {
                    match c {
                        'r' => raw = true,
                        's' => {}
                        _ => {
                            err(io, format!("read: -{}: unsupported option", c));
                            return Ok(2);
                        }
                    }
                }
            }
            _ => names.push(a.clone()),
        }
        i += 1;
    }
    if names.is_empty() {
        names.push("REPLY".into());
    }
    let mut input = InRef(&io.stdin);
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    let mut got_delim = false;
    loop {
        if let Some(n) = nchars {
            if line.len() >= n {
                got_delim = true;
                break;
            }
        }
        match input.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\\' && !raw {
                    match input.read(&mut byte) {
                        Ok(1) if byte[0] == b'\n' => continue,
                        Ok(1) => line.push(byte[0]),
                        _ => break,
                    }
                    continue;
                }
                if byte[0] == delim {
                    got_delim = true;
                    break;
                }
                line.push(byte[0]);
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&line).into_owned();
    let ifs = sh.get_var("IFS").unwrap_or_else(|| " \t\n".into());
    let ws: Vec<char> = ifs.chars().filter(|c| c.is_whitespace()).collect();
    let mut rest = text.trim_matches(|c| ws.contains(&c)).to_string();
    if names.len() == 1 && names[0] == "REPLY" && args.iter().all(|a| a.starts_with('-')) {
        rest = text.clone();
    }
    for (k, n) in names.iter().enumerate() {
        let value = if k == names.len() - 1 {
            std::mem::take(&mut rest)
        } else {
            let idx = rest.find(|c| ifs.contains(c));
            let (head, tail) = match idx {
                Some(i) => (rest[..i].to_string(), rest[i + 1..].trim_start_matches(|c| ws.contains(&c)).to_string()),
                None => (std::mem::take(&mut rest), String::new()),
            };
            rest = tail;
            head
        };
        if let Err(m) = sh.set_var(n, &value) {
            err(io, m);
            return Ok(1);
        }
    }
    Ok(if got_delim || !line.is_empty() { if got_delim { 0 } else { 1 } } else { 1 })
}

fn command(sh: &mut Shell, args: &[String], io: &Io) -> Exec {
    match args.first().map(|s| s.as_str()) {
        Some("-v") | Some("-V") => {
            let verbose = args[0] == "-V";
            let mut st = 0;
            for a in &args[1..] {
                match lookup(sh, a) {
                    Some(kind) => {
                        let _ = if verbose { writeln!(&io.stdout, "{} is {}", a, kind) } else { writeln!(&io.stdout, "{}", a) };
                    }
                    None => st = 1,
                }
            }
            Ok(st)
        }
        Some(_) => {
            // Run bypassing shell functions.
            let name = &args[0];
            if sh.rt.intrinsics.read().unwrap().contains(name.as_str()) {
                return run(sh, args, io);
            }
            let entry = sh.rt.registry.read().unwrap().get(name).cloned();
            match entry {
                Some(e) => {
                    let env = sh.env();
                    Ok(sh.run_plugin(&e, args, &env, io))
                }
                None => {
                    err(io, format!("{}: command not found", name));
                    Ok(127)
                }
            }
        }
        None => Ok(0),
    }
}

fn help(sh: &mut Shell, args: &[String], io: &Io) -> Exec {
    if let Some(name) = args.first() {
        if let Some((_, d)) = NAMES.iter().find(|(n, _)| n == name) {
            if sh.rt.intrinsics.read().unwrap().contains(name.as_str()) {
                let _ = writeln!(&io.stdout, "{}: {} (intrinsic)", name, d);
                return Ok(0);
            }
        }
        let reg = sh.rt.registry.read().unwrap();
        return match reg.get(name) {
            Some(e) => {
                let h = e.command.help();
                let _ = writeln!(&io.stdout, "{}: {}", name, if h.summary.is_empty() { "(no description)" } else { &h.summary });
                if !h.usage.is_empty() {
                    let _ = writeln!(&io.stdout, "usage: {}", h.usage);
                }
                Ok(0)
            }
            None => {
                err(io, format!("help: no help topics match `{}`", name));
                Ok(1)
            }
        };
    }
    let enabled = sh.rt.intrinsics.read().unwrap().clone();
    let _ = writeln!(&io.stdout, "Commands:");
    let reg = sh.rt.registry.read().unwrap();
    let infos = reg.info();
    if infos.is_empty() {
        let _ = writeln!(&io.stdout, "  (none installed)");
    }
    for i in infos {
        let _ = writeln!(&io.stdout, "  {:<12} {}", i.name, i.summary);
    }
    let _ = writeln!(&io.stdout, "Shell intrinsics:");
    for (n, d) in NAMES.iter().filter(|(n, _)| enabled.contains(*n)) {
        let _ = writeln!(&io.stdout, "  {:<12} {}", n, d);
    }
    Ok(0)
}
