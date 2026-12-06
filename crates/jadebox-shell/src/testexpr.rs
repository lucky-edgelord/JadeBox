//! `test` / `[` evaluation, shared by the `[[ ]]` syntax and the `test` plugin.

use crate::command::FsView;
use jadebox_vfs::path::resolve;

/// File predicates (`-e -f -d -s -r -w -x -L`...). `path` is relative to `cwd`.
pub fn file_test(op: &str, path: &str, cwd: &str, fs: &FsView) -> bool {
    let p = match resolve(cwd, path) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let m = match fs.stat(&p) {
        Ok(m) => m,
        Err(_) => return false,
    };
    match op {
        "-e" | "-a" => true,
        "-f" => m.is_file(),
        "-d" => m.is_dir(),
        "-s" => m.size > 0,
        "-r" => m.mode & 0o444 != 0,
        "-w" => m.mode & 0o222 != 0,
        "-x" => m.mode & 0o111 != 0,
        "-L" | "-h" | "-p" | "-S" | "-b" | "-c" | "-t" => false,
        "-g" => m.mode & 0o2000 != 0,
        "-u" => m.mode & 0o4000 != 0,
        "-k" => m.mode & 0o1000 != 0,
        "-O" | "-G" | "-N" => true,
        _ => false,
    }
}

pub fn is_file_op(op: &str) -> bool {
    matches!(op, "-e" | "-a" | "-f" | "-d" | "-s" | "-r" | "-w" | "-x" | "-L" | "-h" | "-p" | "-S" | "-b" | "-c" | "-t" | "-g" | "-u" | "-k" | "-O" | "-G" | "-N")
}

fn parse_int(s: &str) -> Result<i64, String> {
    s.trim().parse::<i64>().map_err(|_| format!("{}: integer expression expected", s))
}

/// Compare two operands with a binary operator (string and integer forms).
pub fn binary(l: &str, op: &str, r: &str, cwd: &str, fs: &FsView) -> Result<bool, String> {
    Ok(match op {
        "=" | "==" => l == r,
        "!=" => l != r,
        "<" => l < r,
        ">" => l > r,
        "-eq" => parse_int(l)? == parse_int(r)?,
        "-ne" => parse_int(l)? != parse_int(r)?,
        "-lt" => parse_int(l)? < parse_int(r)?,
        "-le" => parse_int(l)? <= parse_int(r)?,
        "-gt" => parse_int(l)? > parse_int(r)?,
        "-ge" => parse_int(l)? >= parse_int(r)?,
        "-nt" | "-ot" => {
            let mt = |p: &str| resolve(cwd, p).ok().and_then(|p| fs.stat(&p).ok()).map(|m| m.modified_epoch_ms);
            match (mt(l), mt(r)) {
                (Some(a), Some(b)) => {
                    if op == "-nt" {
                        a > b
                    } else {
                        a < b
                    }
                }
                (Some(_), None) => op == "-nt",
                (None, Some(_)) => op == "-ot",
                _ => false,
            }
        }
        "-ef" => match (resolve(cwd, l), resolve(cwd, r)) {
            (Ok(a), Ok(b)) => a == b && fs.exists(&a),
            _ => false,
        },
        _ => return Err(format!("{}: binary operator expected", op)),
    })
}

fn is_binop(s: &str) -> bool {
    matches!(s, "=" | "==" | "!=" | "<" | ">" | "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" | "-nt" | "-ot" | "-ef")
}

/// Evaluate POSIX `test` arguments (without the trailing `]`).
pub fn eval_test(args: &[String], cwd: &str, fs: &FsView) -> Result<bool, String> {
    if args.is_empty() {
        return Ok(false);
    }
    let mut p = TP { a: args, i: 0, cwd, fs };
    let r = p.or()?;
    if p.i != args.len() {
        return Err(format!("{}: unexpected argument", args[p.i]));
    }
    Ok(r)
}

struct TP<'a> {
    a: &'a [String],
    i: usize,
    cwd: &'a str,
    fs: &'a FsView,
}

impl TP<'_> {
    fn left(&self) -> usize {
        self.a.len() - self.i
    }
    fn at(&self, k: usize) -> Option<&str> {
        self.a.get(self.i + k).map(|s| s.as_str())
    }
    fn or(&mut self) -> Result<bool, String> {
        let mut v = self.and()?;
        while self.at(0) == Some("-o") && self.left() > 1 {
            self.i += 1;
            let r = self.and()?;
            v = v || r;
        }
        Ok(v)
    }
    fn and(&mut self) -> Result<bool, String> {
        let mut v = self.not()?;
        while self.at(0) == Some("-a") && self.left() > 1 {
            self.i += 1;
            let r = self.not()?;
            v = v && r;
        }
        Ok(v)
    }
    fn not(&mut self) -> Result<bool, String> {
        if self.at(0) == Some("!") && self.left() > 1 && !(self.left() == 3 && self.at(1).map(is_binop).unwrap_or(false)) {
            self.i += 1;
            return Ok(!self.not()?);
        }
        self.primary()
    }
    fn primary(&mut self) -> Result<bool, String> {
        let t = self.at(0).ok_or("argument expected")?.to_string();
        if self.left() >= 3 && self.at(1).map(is_binop).unwrap_or(false) {
            let (l, op, r) = (t, self.at(1).unwrap().to_string(), self.at(2).unwrap().to_string());
            self.i += 3;
            return binary(&l, &op, &r, self.cwd, self.fs);
        }
        if t == "(" && self.left() >= 3 {
            self.i += 1;
            let v = self.or()?;
            if self.at(0) != Some(")") {
                return Err("`)` expected".into());
            }
            self.i += 1;
            return Ok(v);
        }
        if self.left() >= 2 && t.starts_with('-') && t.len() == 2 {
            let arg = self.at(1).unwrap().to_string();
            match t.as_str() {
                "-z" => {
                    self.i += 2;
                    return Ok(arg.is_empty());
                }
                "-n" => {
                    self.i += 2;
                    return Ok(!arg.is_empty());
                }
                op if is_file_op(op) => {
                    self.i += 2;
                    return Ok(file_test(op, &arg, self.cwd, self.fs));
                }
                _ => {}
            }
        }
        self.i += 1;
        Ok(!t.is_empty())
    }
}
