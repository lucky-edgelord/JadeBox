//! Shell arithmetic (`$(( ))`, `(( ))`, `for ((;;))`): 64-bit signed integers,
//! C operator precedence, assignment operators, `++`/`--`, ternary.

pub trait ArithVars {
    fn get(&mut self, name: &str) -> String;
    fn set(&mut self, name: &str, value: i64);
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(i64),
    Ident(String),
    Op(&'static str),
}

const OPS: &[&str] = &[
    "<<=", ">>=", "**", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "+", "-", "*", "/",
    "%", "<", ">", "=", "!", "~", "&", "|", "^", "?", ":", "(", ")", ",",
];

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '#') {
                i += 1;
            }
            let t: String = c[start..i].iter().collect();
            out.push(Tok::Num(parse_num(&t)?));
        } else if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(c[start..i].iter().collect()));
        } else {
            let rest: String = c[i..c.len().min(i + 3)].iter().collect();
            let op = OPS.iter().find(|o| rest.starts_with(**o)).ok_or_else(|| format!("syntax error: invalid arithmetic operator `{}`", ch))?;
            out.push(Tok::Op(op));
            i += op.len();
        }
    }
    Ok(out)
}

fn parse_num(t: &str) -> Result<i64, String> {
    let bad = || format!("invalid number `{}`", t);
    if let Some((base, digits)) = t.split_once('#') {
        let b: u32 = base.parse().map_err(|_| bad())?;
        if !(2..=36).contains(&b) {
            return Err(bad());
        }
        return i64::from_str_radix(digits, b).map_err(|_| bad());
    }
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return i64::from_str_radix(h, 16).map_err(|_| bad());
    }
    if t.len() > 1 && t.starts_with('0') {
        return i64::from_str_radix(&t[1..], 8).map_err(|_| bad());
    }
    t.parse().map_err(|_| bad())
}

struct P<'a, V: ArithVars> {
    t: Vec<Tok>,
    i: usize,
    v: &'a mut V,
    depth: u32,
    /// When false we are in a short-circuited branch: evaluate nothing with side effects.
    live: bool,
}

/// Evaluate an arithmetic expression.
pub fn eval<V: ArithVars>(expr: &str, vars: &mut V) -> Result<i64, String> {
    let t = lex(expr)?;
    if t.is_empty() {
        return Ok(0);
    }
    let mut p = P { t, i: 0, v: vars, depth: 0, live: true };
    let r = p.comma()?;
    if p.i < p.t.len() {
        return Err(format!("syntax error in expression (error token is `{:?}`)", p.t[p.i]));
    }
    Ok(r)
}

fn prec(op: &str) -> Option<u8> {
    Some(match op {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        "**" => 11,
        _ => return None,
    })
}

impl<'a, V: ArithVars> P<'a, V> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn is_op(&self, o: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(x)) if *x == o)
    }
    fn var(&mut self, name: &str) -> Result<i64, String> {
        let s = self.v.get(name);
        let s = s.trim();
        if s.is_empty() {
            return Ok(0);
        }
        if s.chars().next().map(|c| c.is_ascii_alphabetic() || c == '_').unwrap_or(false) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            self.depth += 1;
            if self.depth > 64 {
                return Err("expression recursion level exceeded".into());
            }
            let r = self.var(s);
            self.depth -= 1;
            return r;
        }
        if let Ok(n) = parse_num(s) {
            return Ok(n);
        }
        eval(s, self.v)
    }
    fn set(&mut self, name: &str, val: i64) {
        if self.live {
            self.v.set(name, val)
        }
    }

    fn comma(&mut self) -> Result<i64, String> {
        let mut v = self.assign()?;
        while self.is_op(",") {
            self.i += 1;
            v = self.assign()?;
        }
        Ok(v)
    }

    fn assign(&mut self) -> Result<i64, String> {
        if let (Some(Tok::Ident(name)), Some(Tok::Op(op))) = (self.t.get(self.i).cloned(), self.t.get(self.i + 1).cloned()) {
            if matches!(op, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "<<=" | ">>=" | "&=" | "|=" | "^=") {
                self.i += 2;
                let rhs = self.assign()?;
                let cur = if op == "=" { 0 } else { self.var(&name)? };
                let v = match op {
                    "=" => rhs,
                    "+=" => cur.wrapping_add(rhs),
                    "-=" => cur.wrapping_sub(rhs),
                    "*=" => cur.wrapping_mul(rhs),
                    "/=" => checked_div(cur, rhs)?,
                    "%=" => checked_rem(cur, rhs)?,
                    "<<=" => cur.wrapping_shl(rhs as u32),
                    ">>=" => cur.wrapping_shr(rhs as u32),
                    "&=" => cur & rhs,
                    "|=" => cur | rhs,
                    _ => cur ^ rhs,
                };
                self.set(&name, v);
                return Ok(v);
            }
        }
        self.ternary()
    }

    fn ternary(&mut self) -> Result<i64, String> {
        let c = self.binary(1)?;
        if self.is_op("?") {
            self.i += 1;
            let live = self.live;
            self.live = live && c != 0;
            let a = self.assign()?;
            if !self.is_op(":") {
                return Err("expected `:` in conditional expression".into());
            }
            self.i += 1;
            self.live = live && c == 0;
            let b = self.assign()?;
            self.live = live;
            return Ok(if c != 0 { a } else { b });
        }
        Ok(c)
    }

    fn binary(&mut self, min: u8) -> Result<i64, String> {
        let mut l = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Op(o)) => *o,
                _ => break,
            };
            let p = match prec(op) {
                Some(p) if p >= min => p,
                _ => break,
            };
            self.i += 1;
            let live = self.live;
            if op == "&&" {
                self.live = live && l != 0;
            } else if op == "||" {
                self.live = live && l == 0;
            }
            let next_min = if op == "**" { p } else { p + 1 };
            let r = self.binary(next_min)?;
            self.live = live;
            l = match op {
                "||" => ((l != 0) || (r != 0)) as i64,
                "&&" => ((l != 0) && (r != 0)) as i64,
                "|" => l | r,
                "^" => l ^ r,
                "&" => l & r,
                "==" => (l == r) as i64,
                "!=" => (l != r) as i64,
                "<" => (l < r) as i64,
                ">" => (l > r) as i64,
                "<=" => (l <= r) as i64,
                ">=" => (l >= r) as i64,
                "<<" => l.wrapping_shl(r as u32),
                ">>" => l.wrapping_shr(r as u32),
                "+" => l.wrapping_add(r),
                "-" => l.wrapping_sub(r),
                "*" => l.wrapping_mul(r),
                "/" => {
                    if self.live {
                        checked_div(l, r)?
                    } else {
                        0
                    }
                }
                "%" => {
                    if self.live {
                        checked_rem(l, r)?
                    } else {
                        0
                    }
                }
                "**" => {
                    if r < 0 {
                        return Err("exponent less than 0".into());
                    }
                    l.wrapping_pow(r.min(u32::MAX as i64) as u32)
                }
                _ => unreachable!(),
            };
        }
        Ok(l)
    }

    fn unary(&mut self) -> Result<i64, String> {
        match self.peek().cloned() {
            Some(Tok::Op("-")) => {
                self.i += 1;
                Ok(self.unary()?.wrapping_neg())
            }
            Some(Tok::Op("+")) => {
                self.i += 1;
                self.unary()
            }
            Some(Tok::Op("!")) => {
                self.i += 1;
                Ok((self.unary()? == 0) as i64)
            }
            Some(Tok::Op("~")) => {
                self.i += 1;
                Ok(!self.unary()?)
            }
            Some(Tok::Op(op @ ("++" | "--"))) => {
                self.i += 1;
                match self.peek().cloned() {
                    Some(Tok::Ident(n)) => {
                        self.i += 1;
                        let v = self.var(&n)? + if op == "++" { 1 } else { -1 };
                        self.set(&n, v);
                        Ok(v)
                    }
                    _ => Err(format!("`{}` requires a variable", op)),
                }
            }
            _ => self.postfix(),
        }
    }

    fn postfix(&mut self) -> Result<i64, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.i += 1;
                Ok(n)
            }
            Some(Tok::Ident(n)) => {
                self.i += 1;
                let v = self.var(&n)?;
                if let Some(Tok::Op(op @ ("++" | "--"))) = self.peek().cloned() {
                    self.i += 1;
                    self.set(&n, v + if op == "++" { 1 } else { -1 });
                }
                Ok(v)
            }
            Some(Tok::Op("(")) => {
                self.i += 1;
                let v = self.comma()?;
                if !self.is_op(")") {
                    return Err("expected `)`".into());
                }
                self.i += 1;
                Ok(v)
            }
            Some(t) => Err(format!("syntax error: operand expected (error token is `{:?}`)", t)),
            None => Err("syntax error: operand expected".into()),
        }
    }
}

fn checked_div(a: i64, b: i64) -> Result<i64, String> {
    if b == 0 {
        Err("division by 0".into())
    } else {
        Ok(a.wrapping_div(b))
    }
}

fn checked_rem(a: i64, b: i64) -> Result<i64, String> {
    if b == 0 {
        Err("division by 0".into())
    } else {
        Ok(a.wrapping_rem(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    impl ArithVars for HashMap<String, String> {
        fn get(&mut self, n: &str) -> String {
            HashMap::get(self, n).cloned().unwrap_or_default()
        }
        fn set(&mut self, n: &str, v: i64) {
            self.insert(n.into(), v.to_string());
        }
    }

    #[test]
    fn evaluates() {
        let mut v: HashMap<String, String> = HashMap::new();
        v.insert("x".into(), "5".into());
        assert_eq!(eval("1 + 2 * 3", &mut v).unwrap(), 7);
        assert_eq!(eval("(1 + 2) * 3", &mut v).unwrap(), 9);
        assert_eq!(eval("2 ** 3 ** 2", &mut v).unwrap(), 512);
        assert_eq!(eval("x * 2", &mut v).unwrap(), 10);
        assert_eq!(eval("x++", &mut v).unwrap(), 5);
        assert_eq!(v["x"], "6");
        assert_eq!(eval("y += 3, y", &mut v).unwrap(), 3);
        assert_eq!(eval("x > 3 ? 1 : 0", &mut v).unwrap(), 1);
        assert_eq!(eval("0 && (z = 1)", &mut v).unwrap(), 0);
        assert!(!v.contains_key("z"));
        assert_eq!(eval("0x10 + 010 + 2#11", &mut v).unwrap(), 16 + 8 + 3);
        assert!(eval("1 / 0", &mut v).is_err());
        assert_eq!(eval("-3 % 2", &mut v).unwrap(), -1);
    }
}
