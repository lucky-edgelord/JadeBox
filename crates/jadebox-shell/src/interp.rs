//! The interpreter: shell state, control flow, pipelines, redirections and
//! command dispatch (functions → intrinsics → registered plugins).

use crate::ast::*;
use crate::command::{CommandContext, FsView, HostServices, Registry};
use crate::intrinsics;
use crate::io::{pipe, Abort, Budget, InRef, Input, Io, OutRef, Output};
use crate::parser::{parse, ParseError};
use jadebox_vfs::path::resolve;
use jadebox_vfs::{MountTable, Pool, Vfs};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Non-local control flow.
#[derive(Debug)]
pub enum Ctl {
    Exit(i32),
    Return(i32),
    Break(u32),
    Continue(u32),
    /// Expansion failed after printing its own message; the command's status.
    Failed(i32),
    Abort(Abort),
}

impl From<Abort> for Ctl {
    fn from(a: Abort) -> Self {
        Ctl::Abort(a)
    }
}

pub type Exec = Result<i32, Ctl>;

/// Interpreter limits.
#[derive(Debug, Clone)]
pub struct ShellLimits {
    /// Pipeline stages that may run concurrently. Pipelines longer than this run stage by stage, buffered.
    pub cpus: usize,
    pub max_call_depth: usize,
    /// Cap on captured stdout/stderr per tool call (truncated beyond).
    pub max_output_bytes: usize,
    /// Cap on a buffered pipe or command substitution (error beyond).
    pub max_pipe_buffer: usize,
    pub random_seed: u64,
}

impl Default for ShellLimits {
    fn default() -> Self {
        ShellLimits {
            cpus: 1,
            max_call_depth: 200,
            max_output_bytes: 1 << 20,
            max_pipe_buffer: 64 << 20,
            random_seed: 0x5eed_1234,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandStat {
    pub calls: u64,
    pub failures: u64,
    pub total_ms: u64,
}

/// Counters exposed through `status`.
#[derive(Debug, Default)]
pub struct ShellStats {
    pub commands: AtomicU64,
    pub not_found: AtomicU64,
    pub plugin_panics: AtomicU64,
    pub per_command: Mutex<BTreeMap<String, CommandStat>>,
}

/// State shared by a shell and all its subshells.
pub struct Runtime {
    pub fs: Arc<MountTable>,
    pub registry: RwLock<Registry>,
    pub intrinsics: RwLock<BTreeSet<String>>,
    pub limits: ShellLimits,
    pub stats: ShellStats,
    /// Pool charged for pipe buffers and captured output (the sandbox memory pool).
    pub memory: Option<Arc<Pool>>,
    pub host: Arc<dyn HostServices>,
    pub cancel: Arc<AtomicBool>,
}

impl Runtime {
    pub fn new(fs: Arc<MountTable>, registry: Registry, limits: ShellLimits, host: Arc<dyn HostServices>) -> Arc<Self> {
        Arc::new(Runtime {
            fs,
            registry: RwLock::new(registry),
            intrinsics: RwLock::new(intrinsics::NAMES.iter().map(|(n, _)| n.to_string()).collect()),
            limits,
            stats: ShellStats::default(),
            memory: None,
            host,
            cancel: Arc::new(AtomicBool::new(false)),
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Var {
    pub value: String,
    pub exported: bool,
    pub readonly: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShellOpts {
    pub errexit: bool,
    pub nounset: bool,
    pub xtrace: bool,
    pub pipefail: bool,
    pub noglob: bool,
}

/// Result of running a script.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aborted: Option<Abort>,
    pub duration_ms: u64,
    pub steps: u64,
}

/// Serializable shell state (variables, functions as source are not kept — see `SavedShell`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedShell {
    pub cwd: String,
    pub vars: BTreeMap<String, Var>,
    pub positional: Vec<String>,
    pub last_status: i32,
    pub opts: ShellOpts,
    /// Function definitions as source text.
    pub functions: BTreeMap<String, String>,
    pub rng: u64,
}

#[derive(Clone)]
pub struct Shell {
    pub rt: Arc<Runtime>,
    pub vars: HashMap<String, Var>,
    pub functions: HashMap<String, (Arc<Cmd>, String)>,
    pub positional: Vec<String>,
    pub arg0: String,
    pub cwd: String,
    pub last_status: i32,
    pub opts: ShellOpts,
    pub(crate) locals: Vec<HashMap<String, Option<Var>>>,
    pub(crate) depth: usize,
    pub(crate) budget: Arc<Budget>,
    pub(crate) in_condition: u32,
    pub(crate) rng: u64,
    pub(crate) exit_trap: Option<String>,
    /// Source text of the script being run (used to record function bodies).
    pub(crate) source: Arc<str>,
}

pub(crate) fn status_of(r: Exec) -> Result<i32, Abort> {
    match r {
        Ok(s) | Err(Ctl::Exit(s)) | Err(Ctl::Return(s)) | Err(Ctl::Failed(s)) => Ok(s),
        Err(Ctl::Break(_)) | Err(Ctl::Continue(_)) => Ok(0),
        Err(Ctl::Abort(a)) => Err(a),
    }
}

impl Shell {
    pub fn new(rt: Arc<Runtime>, cwd: &str, env: &BTreeMap<String, String>) -> Self {
        let mut vars = HashMap::new();
        for (k, v) in env {
            vars.insert(k.clone(), Var { value: v.clone(), exported: true, readonly: false });
        }
        let seed = rt.limits.random_seed;
        let mut sh = Shell {
            rt,
            vars,
            functions: HashMap::new(),
            positional: Vec::new(),
            arg0: "jadebox".into(),
            cwd: jadebox_vfs::path::normalize(cwd),
            last_status: 0,
            opts: ShellOpts::default(),
            locals: Vec::new(),
            depth: 0,
            budget: Budget::unlimited(),
            in_condition: 0,
            rng: seed | 1,
            exit_trap: None,
            source: Arc::from(""),
        };
        let cwd = sh.cwd.clone();
        sh.set_exported("PWD", &cwd);
        if !sh.vars.contains_key("IFS") {
            sh.vars.insert("IFS".into(), Var { value: " \t\n".into(), exported: false, readonly: false });
        }
        sh
    }

    /// Parse without running.
    pub fn check_syntax(src: &str) -> Result<(), ParseError> {
        parse(src).map(|_| ())
    }

    /// Run a script with the given stdin; capture stdout/stderr.
    pub fn run(&mut self, src: &str, stdin: &[u8]) -> RunOutput {
        let limits = self.rt.limits.clone();
        self.rt.cancel.store(false, Ordering::Relaxed);
        self.budget = Budget::new(self.rt.cancel.clone());
        let mem = self.rt.memory.clone();
        let out = Output::capture(limits.max_output_bytes, false, mem.clone(), Some(self.budget.clone()));
        let err = Output::capture(limits.max_output_bytes, false, mem, Some(self.budget.clone()));
        let io = Io { stdin: Input::bytes(stdin.to_vec()), stdout: out.clone(), stderr: err.clone() };
        let mut aborted = None;
        let code = match parse(src) {
            Err(e) => {
                let _ = writeln!(&err, "jadebox: {}", e);
                2
            }
            Ok(script) => {
                self.source = Arc::from(src);
                let r = self.exec_script(&script, &io);
                let mut code = match status_of(r) {
                    Ok(s) => s,
                    Err(a) => {
                        let _ = writeln!(&Output::clone(&err).without_budget(), "jadebox: {}", a);
                        let s = a.status();
                        aborted = Some(a);
                        s
                    }
                };
                if let Some(trap) = self.exit_trap.take() {
                    if aborted.is_none() {
                        if let Ok(s) = parse(&trap) {
                            let saved = self.last_status;
                            let _ = self.exec_script(&s, &io);
                            self.last_status = saved;
                        }
                    }
                }
                code &= 0xff;
                code
            }
        };
        self.last_status = code;
        let (o, ot) = out.take();
        let (e, et) = err.take();
        RunOutput {
            stdout: String::from_utf8_lossy(&o).into_owned(),
            stderr: String::from_utf8_lossy(&e).into_owned(),
            exit_code: code,
            stdout_truncated: ot,
            stderr_truncated: et,
            aborted,
            duration_ms: self.budget.elapsed_ms(),
            steps: self.budget.steps(),
        }
    }

    /// Cancel the running call (from another thread).
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.rt.cancel.clone()
    }

    // ------------------------------------------------------------ state

    pub fn save(&self) -> SavedShell {
        SavedShell {
            cwd: self.cwd.clone(),
            vars: self.vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            positional: self.positional.clone(),
            last_status: self.last_status,
            opts: self.opts.clone(),
            functions: self.functions.iter().map(|(k, (_, src))| (k.clone(), src.clone())).collect(),
            rng: self.rng,
        }
    }

    pub fn restore(&mut self, s: &SavedShell) {
        self.cwd = s.cwd.clone();
        self.vars = s.vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        self.positional = s.positional.clone();
        self.last_status = s.last_status;
        self.opts = s.opts.clone();
        self.rng = s.rng;
        self.functions.clear();
        for src in s.functions.values() {
            if let Ok(script) = parse(src) {
                for item in &script {
                    if let Some(Cmd::FuncDef(name, body)) = item.and_or.first.cmds.first() {
                        self.functions.insert(name.clone(), (body.clone(), src.clone()));
                    }
                }
            }
        }
    }

    pub fn get_var(&self, name: &str) -> Option<String> {
        match name {
            "?" => Some(self.last_status.to_string()),
            "#" => Some(self.positional.len().to_string()),
            "$" => Some("1".into()),
            "!" => Some(String::new()),
            "0" => Some(self.arg0.clone()),
            "@" | "*" => Some(self.positional.join(" ")),
            "-" => {
                let mut f = String::new();
                if self.opts.errexit {
                    f.push('e');
                }
                if self.opts.nounset {
                    f.push('u');
                }
                if self.opts.xtrace {
                    f.push('x');
                }
                if self.opts.noglob {
                    f.push('f');
                }
                Some(f)
            }
            n if n.chars().all(|c| c.is_ascii_digit()) => {
                let i: usize = n.parse().ok()?;
                self.positional.get(i.checked_sub(1)?).cloned()
            }
            "PWD" => Some(self.cwd.clone()),
            _ => self.vars.get(name).map(|v| v.value.clone()),
        }
    }

    pub(crate) fn next_random(&mut self) -> u64 {
        // xorshift64*: deterministic per seed, so episodes are reproducible.
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn set_var(&mut self, name: &str, value: &str) -> Result<(), String> {
        if let Some(v) = self.vars.get_mut(name) {
            if v.readonly {
                return Err(format!("{}: readonly variable", name));
            }
            v.value = value.to_string();
        } else {
            self.vars.insert(name.into(), Var { value: value.into(), exported: false, readonly: false });
        }
        Ok(())
    }

    pub fn set_exported(&mut self, name: &str, value: &str) {
        let v = self.vars.entry(name.into()).or_default();
        v.value = value.into();
        v.exported = true;
    }

    pub fn unset_var(&mut self, name: &str) -> Result<(), String> {
        if self.vars.get(name).map(|v| v.readonly).unwrap_or(false) {
            return Err(format!("{}: cannot unset: readonly variable", name));
        }
        self.vars.remove(name);
        Ok(())
    }

    /// Exported variables (the environment plugins see).
    pub fn env(&self) -> BTreeMap<String, String> {
        let mut m: BTreeMap<String, String> = self.vars.iter().filter(|(_, v)| v.exported).map(|(k, v)| (k.clone(), v.value.clone())).collect();
        m.insert("PWD".into(), self.cwd.clone());
        m
    }

    /// Declare a local variable in the innermost function scope.
    pub(crate) fn make_local(&mut self, name: &str) -> Result<(), String> {
        let old = self.vars.get(name).cloned();
        let scope = self.locals.last_mut().ok_or("local: can only be used in a function")?;
        scope.entry(name.to_string()).or_insert(old);
        Ok(())
    }

    pub(crate) fn resolve_path(&self, p: &str) -> Result<String, String> {
        resolve(&self.cwd, p).map_err(|e| e.to_string())
    }

    pub(crate) fn cond<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.in_condition += 1;
        let r = f(self);
        self.in_condition -= 1;
        r
    }

    // ------------------------------------------------------------ execution

    pub(crate) fn exec_script(&mut self, s: &Script, io: &Io) -> Exec {
        let mut status = 0;
        for item in s {
            status = self.exec_and_or(&item.and_or, io)?;
        }
        Ok(status)
    }

    fn exec_and_or(&mut self, ao: &AndOr, io: &Io) -> Exec {
        let n = ao.rest.len();
        let mut status = if n > 0 { self.cond(|s| s.exec_pipeline(&ao.first, io))? } else { self.exec_pipeline(&ao.first, io)? };
        for (k, (conn, p)) in ao.rest.iter().enumerate() {
            let run = match conn {
                Connector::And => status == 0,
                Connector::Or => status != 0,
            };
            if run {
                status = if k == n - 1 { self.exec_pipeline(p, io)? } else { self.cond(|s| s.exec_pipeline(p, io))? };
            }
        }
        self.last_status = status;
        Ok(status)
    }

    fn exec_pipeline(&mut self, p: &Pipeline, io: &Io) -> Exec {
        self.budget.check()?;
        let status = if p.cmds.len() == 1 {
            if p.negate {
                self.cond(|s| s.exec_cmd(&p.cmds[0], io))?
            } else {
                self.exec_cmd(&p.cmds[0], io)?
            }
        } else {
            self.exec_multi(p, io)?
        };
        let status = if p.negate { (status == 0) as i32 } else { status };
        self.last_status = status;
        if status != 0 && !p.negate && self.opts.errexit && self.in_condition == 0 {
            return Err(Ctl::Exit(status));
        }
        Ok(status)
    }

    fn exec_multi(&mut self, p: &Pipeline, io: &Io) -> Exec {
        let n = p.cmds.len();
        let threads = cfg!(not(all(target_family = "wasm", target_os = "unknown")));
        let statuses: Vec<Result<i32, Abort>> = if threads && self.rt.limits.cpus >= n {
            let mut readers = Vec::new();
            let mut writers = Vec::new();
            for _ in 0..n - 1 {
                let (w, r) = pipe();
                writers.push(Some(w));
                readers.push(Some(r));
            }
            std::thread::scope(|sc| {
                let mut handles = Vec::new();
                for i in 0..n {
                    let stdin = if i == 0 { io.stdin.clone() } else { Input::pipe(readers[i - 1].take().unwrap()) };
                    let last = i == n - 1;
                    let stdout = if last { io.stdout.clone() } else { Output::pipe(writers[i].take().unwrap(), Some(self.budget.clone())) };
                    let stage_io = Io { stdin, stdout, stderr: io.stderr.clone() };
                    let mut sh = self.clone();
                    sh.in_condition = 0;
                    let cmd = &p.cmds[i];
                    handles.push(sc.spawn(move || {
                        let r = status_of(sh.exec_cmd(cmd, &stage_io));
                        if !last {
                            let _ = stage_io.stdout.close();
                        }
                        r
                    }));
                }
                handles.into_iter().map(|h| h.join().unwrap_or(Ok(126))).collect()
            })
        } else {
            let mut input = io.stdin.clone();
            let mut out = Vec::new();
            for (i, cmd) in p.cmds.iter().enumerate() {
                let last = i == n - 1;
                let stdout = if last {
                    io.stdout.clone()
                } else {
                    Output::capture(self.rt.limits.max_pipe_buffer, true, self.rt.memory.clone(), Some(self.budget.clone()))
                };
                let mut sh = self.clone();
                sh.in_condition = 0;
                let r = status_of(sh.exec_cmd(cmd, &Io { stdin: input.clone(), stdout: stdout.clone(), stderr: io.stderr.clone() }));
                let abort = matches!(r, Err(_));
                out.push(r);
                if abort {
                    break;
                }
                if !last {
                    input = Input::bytes(stdout.take().0);
                }
            }
            out
        };
        let mut codes = Vec::new();
        for s in statuses {
            codes.push(s?);
        }
        let last = *codes.last().unwrap_or(&0);
        if self.opts.pipefail {
            Ok(codes.iter().rev().find(|&&c| c != 0).copied().unwrap_or(0))
        } else {
            Ok(last)
        }
    }

    pub(crate) fn exec_cmd(&mut self, cmd: &Cmd, io: &Io) -> Exec {
        match cmd {
            Cmd::Simple(sc) => self.exec_simple(sc, io),
            Cmd::Compound(c, redirs) => {
                let (io2, files) = match self.apply_redirects(redirs, io) {
                    Ok(x) => x,
                    Err(Ctl::Failed(s)) => return Ok(s),
                    Err(e) => return Err(e),
                };
                let r = self.exec_compound(c, &io2);
                let st = close_files(&files, &io.stderr);
                match r {
                    Ok(s) if s == 0 && st != 0 => Ok(st),
                    other => other,
                }
            }
            Cmd::FuncDef(name, body) => {
                let src = function_source(&self.source, name);
                self.functions.insert(name.clone(), (body.clone(), src));
                Ok(0)
            }
        }
    }

    fn loop_body(&mut self, body: &Script, io: &Io, status: &mut i32) -> Result<bool, Ctl> {
        match self.exec_script(body, io) {
            Ok(s) => {
                *status = s;
                Ok(true)
            }
            Err(Ctl::Break(n)) if n > 1 => Err(Ctl::Break(n - 1)),
            Err(Ctl::Break(_)) => Ok(false),
            Err(Ctl::Continue(n)) if n > 1 => Err(Ctl::Continue(n - 1)),
            Err(Ctl::Continue(_)) => Ok(true),
            Err(e) => Err(e),
        }
    }

    fn exec_compound(&mut self, c: &Compound, io: &Io) -> Exec {
        match c {
            Compound::Brace(s) => self.exec_script(s, io),
            Compound::Subshell(s) => {
                let mut sub = self.clone();
                sub.locals.clear();
                Ok(status_of(sub.exec_script(s, io))?)
            }
            Compound::If { branches, else_ } => {
                for (cond, body) in branches {
                    let c = self.cond(|s| s.exec_script(cond, io))?;
                    if c == 0 {
                        return self.exec_script(body, io);
                    }
                }
                match else_ {
                    Some(e) => self.exec_script(e, io),
                    None => Ok(0),
                }
            }
            Compound::While { cond, body, until } => {
                let mut status = 0;
                loop {
                    self.budget.step()?;
                    let c = self.cond(|s| s.exec_script(cond, io));
                    let c = match c {
                        Ok(c) => c,
                        Err(Ctl::Break(_)) => break,
                        Err(e) => return Err(e),
                    };
                    if (c == 0) == *until {
                        break;
                    }
                    if !self.loop_body(body, io, &mut status)? {
                        break;
                    }
                }
                Ok(status)
            }
            Compound::For { var, items, body } => {
                let values = match items {
                    Some(ws) => {
                        let mut v = Vec::new();
                        for w in ws {
                            v.extend(self.expand_fields(w, io)?);
                        }
                        v
                    }
                    None => self.positional.clone(),
                };
                let mut status = 0;
                for val in values {
                    self.budget.step()?;
                    if let Err(m) = self.set_var(var, &val) {
                        let _ = writeln!(&io.stderr, "jadebox: {}", m);
                        return Ok(1);
                    }
                    if !self.loop_body(body, io, &mut status)? {
                        break;
                    }
                }
                Ok(status)
            }
            Compound::ForArith { init, cond, step, body } => {
                self.arith(init, io)?;
                let mut status = 0;
                loop {
                    self.budget.step()?;
                    if !cond.trim().is_empty() && self.arith(cond, io)? == 0 {
                        break;
                    }
                    if !self.loop_body(body, io, &mut status)? {
                        break;
                    }
                    self.arith(step, io)?;
                }
                Ok(status)
            }
            Compound::Case { word, arms } => {
                let w = self.expand_string(word, io)?;
                let mut matched = false;
                let mut status = 0;
                for arm in arms {
                    if !matched {
                        for pat in &arm.patterns {
                            let p = self.expand_pattern(pat, io)?;
                            if crate::glob::matches(&p, &w) {
                                matched = true;
                                break;
                            }
                        }
                    }
                    if matched {
                        status = self.exec_script(&arm.body, io)?;
                        if !arm.fallthrough {
                            break;
                        }
                    }
                }
                Ok(status)
            }
            Compound::Cond(e) => match self.eval_cond(e, io)? {
                Ok(b) => Ok(if b { 0 } else { 1 }),
                Err(m) => {
                    let _ = writeln!(&io.stderr, "jadebox: [[: {}", m);
                    Ok(2)
                }
            },
            Compound::Arith(expr) => Ok(if self.arith(expr, io)? != 0 { 0 } else { 1 }),
        }
    }

    /// Evaluate an arithmetic expression (with `$` expansions first).
    pub(crate) fn arith(&mut self, expr: &str, io: &Io) -> Result<i64, Ctl> {
        let text = if expr.contains('$') || expr.contains('`') {
            let parts = crate::parser::parse_expandable(expr);
            self.expand_string(&vec![WordPart::DQuoted(parts)], io)?
        } else {
            expr.to_string()
        };
        struct V<'a>(&'a mut Shell);
        impl crate::arith::ArithVars for V<'_> {
            fn get(&mut self, n: &str) -> String {
                self.0.get_var(n).unwrap_or_default()
            }
            fn set(&mut self, n: &str, v: i64) {
                let _ = self.0.set_var(n, &v.to_string());
            }
        }
        crate::arith::eval(&text, &mut V(self)).map_err(|m| {
            let _ = writeln!(&io.stderr, "jadebox: {}: {}", text.trim(), m);
            Ctl::Failed(1)
        })
    }

    fn eval_cond(&mut self, e: &CondExpr, io: &Io) -> Result<Result<bool, String>, Ctl> {
        Ok(Ok(match e {
            CondExpr::Not(x) => match self.eval_cond(x, io)? {
                Ok(b) => !b,
                Err(m) => return Ok(Err(m)),
            },
            CondExpr::And(a, b) => {
                let l = match self.eval_cond(a, io)? {
                    Ok(v) => v,
                    Err(m) => return Ok(Err(m)),
                };
                if !l {
                    false
                } else {
                    match self.eval_cond(b, io)? {
                        Ok(v) => v,
                        Err(m) => return Ok(Err(m)),
                    }
                }
            }
            CondExpr::Or(a, b) => {
                let l = match self.eval_cond(a, io)? {
                    Ok(v) => v,
                    Err(m) => return Ok(Err(m)),
                };
                if l {
                    true
                } else {
                    match self.eval_cond(b, io)? {
                        Ok(v) => v,
                        Err(m) => return Ok(Err(m)),
                    }
                }
            }
            CondExpr::Word(w) => !self.expand_string(w, io)?.is_empty(),
            CondExpr::Unary(op, w) => {
                let v = self.expand_string(w, io)?;
                match op.as_str() {
                    "-z" => v.is_empty(),
                    "-n" => !v.is_empty(),
                    "-v" => self.get_var(&v).is_some(),
                    _ => {
                        let fs = FsView::unrestricted(self.rt.fs.clone());
                        crate::testexpr::file_test(op, &v, &self.cwd, &fs)
                    }
                }
            }
            CondExpr::Binary(l, op, r) => {
                let lv = self.expand_string(l, io)?;
                match op.as_str() {
                    "==" | "=" | "!=" => {
                        let pat = self.expand_pattern(r, io)?;
                        let m = crate::glob::matches(&pat, &lv);
                        if op == "!=" {
                            !m
                        } else {
                            m
                        }
                    }
                    "=~" => {
                        let re = self.expand_regex(r, io)?;
                        match regex_lite::Regex::new(&re) {
                            Ok(rx) => match rx.captures(&lv) {
                                Some(caps) => {
                                    for (i, g) in caps.iter().enumerate() {
                                        let name = if i == 0 { "BASH_REMATCH".to_string() } else { format!("BASH_REMATCH_{}", i) };
                                        let _ = self.set_var(&name, g.map(|m| m.as_str()).unwrap_or(""));
                                    }
                                    true
                                }
                                None => false,
                            },
                            Err(e) => return Ok(Err(format!("invalid regex: {}", e))),
                        }
                    }
                    "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                        let rv = self.expand_string(r, io)?;
                        let a = self.arith(&lv, io)?;
                        let b = self.arith(&rv, io)?;
                        match op.as_str() {
                            "-eq" => a == b,
                            "-ne" => a != b,
                            "-lt" => a < b,
                            "-le" => a <= b,
                            "-gt" => a > b,
                            _ => a >= b,
                        }
                    }
                    _ => {
                        let rv = self.expand_string(r, io)?;
                        let fs = FsView::unrestricted(self.rt.fs.clone());
                        match crate::testexpr::binary(&lv, op, &rv, &self.cwd, &fs) {
                            Ok(b) => b,
                            Err(m) => return Ok(Err(m)),
                        }
                    }
                }
            }
        }))
    }

    // ------------------------------------------------------------ redirections

    /// Apply redirections, returning the new streams and file outputs to close afterwards.
    fn apply_redirects(&mut self, redirs: &[Redirect], io: &Io) -> Result<(Io, Vec<Output>), Ctl> {
        let mut io = io.clone();
        let mut files = Vec::new();
        for r in redirs {
            let fd = r.fd.unwrap_or(match r.op {
                RedirOp::In | RedirOp::DupIn | RedirOp::ReadWrite | RedirOp::HereDoc | RedirOp::HereStr => 0,
                _ => 1,
            });
            if fd > 2 {
                let _ = writeln!(&io.stderr, "jadebox: {}: only file descriptors 0, 1 and 2 are supported", fd);
                close_files(&files, &io.stderr);
                return Err(Ctl::Failed(1));
            }
            let target = match &r.target {
                RedirTarget::HereDoc(slot) => {
                    let body = match slot.get() {
                        Some(w) => self.expand_string(w, io_ref(&io))?,
                        None => String::new(),
                    };
                    io.stdin = Input::bytes(body.into_bytes());
                    continue;
                }
                RedirTarget::Word(w) => {
                    if r.op == RedirOp::HereStr {
                        let mut s = self.expand_string(w, &io)?;
                        s.push('\n');
                        io.stdin = Input::bytes(s.into_bytes());
                        continue;
                    }
                    let fields = self.expand_fields(w, &io)?;
                    if fields.len() != 1 {
                        let _ = writeln!(&io.stderr, "jadebox: {}: ambiguous redirect", word_to_source(w));
                        close_files(&files, &io.stderr);
                        return Err(Ctl::Failed(1));
                    }
                    fields.into_iter().next().unwrap()
                }
            };
            let fail = |files: &Vec<Output>, io: &Io, msg: String| {
                let _ = writeln!(&io.stderr, "jadebox: {}", msg);
                close_files(files, &io.stderr);
                Ctl::Failed(1)
            };
            match r.op {
                RedirOp::In | RedirOp::ReadWrite => {
                    if target == "/dev/null" {
                        io.stdin = Input::null();
                        continue;
                    }
                    if target == "/dev/stdin" {
                        continue;
                    }
                    let p = self.resolve_path(&target).map_err(|m| fail(&files, &io, m))?;
                    match self.rt.fs.read(&p) {
                        Ok(b) => io.stdin = Input::bytes(b),
                        Err(e) => return Err(fail(&files, &io, e.to_string())),
                    }
                }
                RedirOp::Out | RedirOp::Append | RedirOp::OutErr | RedirOp::AppendErr => {
                    let out = match target.as_str() {
                        "/dev/null" => Output::null(),
                        "/dev/stdout" => io.stdout.clone(),
                        "/dev/stderr" => io.stderr.clone(),
                        _ => {
                            let p = self.resolve_path(&target).map_err(|m| fail(&files, &io, m))?;
                            let append = matches!(r.op, RedirOp::Append | RedirOp::AppendErr);
                            let fs: Arc<dyn Vfs> = self.rt.fs.clone();
                            match Output::file(fs, &p, append, Some(self.budget.clone())) {
                                Ok(o) => {
                                    files.push(o.clone());
                                    o
                                }
                                Err(e) => return Err(fail(&files, &io, e.to_string())),
                            }
                        }
                    };
                    if matches!(r.op, RedirOp::OutErr | RedirOp::AppendErr) {
                        io.stdout = out.clone();
                        io.stderr = out;
                    } else if fd == 2 {
                        io.stderr = out;
                    } else if fd == 1 {
                        io.stdout = out;
                    } else {
                        return Err(fail(&files, &io, format!("{}: cannot redirect stdin for writing", fd)));
                    }
                }
                RedirOp::DupOut | RedirOp::DupIn => {
                    let src = match target.as_str() {
                        "1" => Some(io.stdout.clone()),
                        "2" => Some(io.stderr.clone()),
                        "-" => Some(Output::null()),
                        "0" => None,
                        t => return Err(fail(&files, &io, format!("{}: bad file descriptor", t))),
                    };
                    match (fd, src) {
                        (1, Some(o)) => io.stdout = o,
                        (2, Some(o)) => io.stderr = o,
                        _ => {}
                    }
                }
                RedirOp::HereDoc | RedirOp::HereStr => unreachable!(),
            }
        }
        Ok((io, files))
    }

    // ------------------------------------------------------------ simple commands

    fn exec_simple(&mut self, sc: &SimpleCmd, io: &Io) -> Exec {
        self.budget.step()?;
        let mut argv = Vec::new();
        for w in &sc.words {
            match self.expand_fields(w, io) {
                Ok(f) => argv.extend(f),
                Err(Ctl::Failed(s)) => return Ok(s),
                Err(e) => return Err(e),
            }
        }
        let mut assigns = Vec::new();
        for (name, value, append) in &sc.assigns {
            let v = match self.expand_string(value, io) {
                Ok(v) => v,
                Err(Ctl::Failed(s)) => return Ok(s),
                Err(e) => return Err(e),
            };
            assigns.push((name.clone(), v, *append));
        }
        if argv.is_empty() {
            let status_before = self.last_status;
            for (name, v, append) in assigns {
                let val = if append { format!("{}{}", self.get_var(&name).unwrap_or_default(), v) } else { v };
                if let Err(m) = self.set_var(&name, &val) {
                    let _ = writeln!(&io.stderr, "jadebox: {}", m);
                    return Ok(1);
                }
            }
            let (_, files) = match self.apply_redirects(&sc.redirects, io) {
                Ok(x) => x,
                Err(Ctl::Failed(s)) => return Ok(s),
                Err(e) => return Err(e),
            };
            close_files(&files, &io.stderr);
            // Status of the last command substitution, if any ran.
            let used_subst = sc.assigns.iter().any(|(_, w, _)| has_cmdsub(w));
            return Ok(if used_subst { self.last_status } else if status_before != self.last_status { self.last_status } else { 0 });
        }
        if self.opts.xtrace {
            let line: Vec<String> = argv.iter().map(|a| shell_quote(a)).collect();
            let _ = writeln!(&io.stderr, "+ {}", line.join(" "));
        }
        let (io2, files) = match self.apply_redirects(&sc.redirects, io) {
            Ok(x) => x,
            Err(Ctl::Failed(s)) => return Ok(s),
            Err(e) => return Err(e),
        };
        let assigns: Vec<(String, String)> = assigns
            .into_iter()
            .map(|(n, v, append)| {
                let val = if append { format!("{}{}", self.get_var(&n).unwrap_or_default(), v) } else { v };
                (n, val)
            })
            .collect();
        let r = self.dispatch(&argv, &assigns, &io2);
        let st = close_files(&files, &io.stderr);
        match r {
            Ok(0) if st != 0 => Ok(st),
            other => other,
        }
    }

    fn dispatch(&mut self, argv: &[String], assigns: &[(String, String)], io: &Io) -> Exec {
        let name = argv[0].as_str();
        if let Some((body, _)) = self.functions.get(name).cloned() {
            return self.call_function(&body, argv, assigns, io);
        }
        let is_intrinsic = self.rt.intrinsics.read().unwrap().contains(name);
        if is_intrinsic {
            for (n, v) in assigns {
                if let Err(m) = self.set_var(n, v) {
                    let _ = writeln!(&io.stderr, "jadebox: {}", m);
                    return Ok(1);
                }
            }
            return intrinsics::run(self, argv, io);
        }
        let entry = self.rt.registry.read().unwrap().get(name).cloned();
        match entry {
            Some(e) => {
                let mut env = self.env();
                for (n, v) in assigns {
                    env.insert(n.clone(), v.clone());
                }
                let status = self.run_plugin(&e, argv, &env, io);
                self.budget.check()?;
                Ok(status)
            }
            None => {
                self.rt.stats.not_found.fetch_add(1, Ordering::Relaxed);
                let _ = writeln!(&io.stderr, "jadebox: {}: command not found", name);
                Ok(127)
            }
        }
    }

    pub(crate) fn run_plugin(&mut self, e: &crate::command::CommandEntry, argv: &[String], env: &BTreeMap<String, String>, io: &Io) -> i32 {
        let view = FsView::new(self.rt.fs.clone(), e.fs_read.clone(), e.fs_write.clone());
        let budget = self.budget.clone();
        let mut stdin = Checked { inner: InRef(&io.stdin), budget: &budget };
        let mut stdout = BufWriter::with_capacity(8192, Checked { inner: OutRef(&io.stdout), budget: &budget });
        let mut stderr = Checked { inner: OutRef(&io.stderr), budget: &budget };
        let start = crate::io::monotonic_ms();
        let status = {
            let mut ctx = CommandContext {
                argv,
                env,
                cwd: &self.cwd,
                stdin: &mut stdin,
                stdout: &mut stdout,
                stderr: &mut stderr,
                fs: &view,
                budget: &self.budget,
                host: self.rt.host.as_ref(),
                allowed_tools: &e.tools,
            };
            let cmd = e.command.clone();
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cmd.run(&mut ctx))) {
                Ok(s) => s & 0xff,
                Err(p) => {
                    let msg = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    let _ = writeln!(ctx.stderr, "jadebox: {}: plugin crashed: {}", argv[0], msg);
                    self.rt.stats.plugin_panics.fetch_add(1, Ordering::Relaxed);
                    126
                }
            }
        };
        let _ = stdout.flush();
        drop(stdout);
        let elapsed = match (start, crate::io::monotonic_ms()) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        };
        self.rt.stats.commands.fetch_add(1, Ordering::Relaxed);
        let mut per = self.rt.stats.per_command.lock().unwrap();
        let s = per.entry(argv[0].clone()).or_default();
        s.calls += 1;
        s.total_ms += elapsed;
        if status != 0 {
            s.failures += 1;
        }
        status
    }

    pub(crate) fn call_function(&mut self, body: &Arc<Cmd>, argv: &[String], assigns: &[(String, String)], io: &Io) -> Exec {
        if self.depth >= self.rt.limits.max_call_depth {
            let _ = writeln!(&io.stderr, "jadebox: {}: maximum function nesting level exceeded ({})", argv[0], self.rt.limits.max_call_depth);
            return Ok(1);
        }
        let saved_pos = std::mem::replace(&mut self.positional, argv[1..].to_vec());
        self.locals.push(HashMap::new());
        self.depth += 1;
        for (n, v) in assigns {
            let _ = self.make_local(n);
            let _ = self.set_var(n, v);
        }
        let r = self.exec_cmd(body, io);
        self.depth -= 1;
        if let Some(scope) = self.locals.pop() {
            for (k, old) in scope {
                match old {
                    Some(v) => {
                        self.vars.insert(k, v);
                    }
                    None => {
                        self.vars.remove(&k);
                    }
                }
            }
        }
        self.positional = saved_pos;
        match r {
            Err(Ctl::Return(s)) => Ok(s),
            other => other,
        }
    }

    /// Run a nested script in the current shell (used by `eval` and `source`).
    pub(crate) fn run_nested(&mut self, src: &str, io: &Io) -> Exec {
        match parse(src) {
            Ok(s) => {
                let saved = std::mem::replace(&mut self.source, Arc::from(src));
                let r = self.exec_script(&s, io);
                self.source = saved;
                r
            }
            Err(e) => {
                let _ = writeln!(&io.stderr, "jadebox: {}", e);
                Ok(2)
            }
        }
    }

    /// Run a script in a subshell, capturing its stdout (command substitution).
    pub(crate) fn capture(&mut self, s: &Script, io: &Io) -> Result<String, Ctl> {
        let out = Output::capture(self.rt.limits.max_pipe_buffer, true, self.rt.memory.clone(), Some(self.budget.clone()));
        let mut sub = self.clone();
        sub.in_condition = 0;
        let r = sub.exec_script(s, &Io { stdin: io.stdin.clone(), stdout: out.clone(), stderr: io.stderr.clone() });
        self.last_status = status_of(r)?;
        self.rng = sub.rng;
        let (bytes, _) = out.take();
        let mut s = String::from_utf8_lossy(&bytes).into_owned();
        while s.ends_with('\n') {
            s.pop();
        }
        Ok(s)
    }
}

/// Stream wrapper that fails reads/writes once the call's budget is exhausted,
/// so plugins that ignore `ctx.check()` still stop on timeout.
struct Checked<'a, T> {
    inner: T,
    budget: &'a Budget,
}

impl<T: std::io::Read> std::io::Read for Checked<'_, T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.budget.check().map_err(|a| std::io::Error::new(std::io::ErrorKind::Interrupted, a.to_string()))?;
        self.inner.read(buf)
    }
}

impl<T: Write> Write for Checked<'_, T> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.budget.check().map_err(|a| std::io::Error::new(std::io::ErrorKind::Interrupted, a.to_string()))?;
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn io_ref(io: &Io) -> &Io {
    io
}

fn has_cmdsub(w: &Word) -> bool {
    w.iter().any(|p| match p {
        WordPart::CmdSub(_) => true,
        WordPart::DQuoted(ps) => has_cmdsub(ps),
        _ => false,
    })
}

/// Flush and close file outputs; report errors. Returns 1 if any failed.
fn close_files(files: &[Output], stderr: &Output) -> i32 {
    let mut st = 0;
    for f in files {
        if let Err(e) = f.close() {
            let _ = writeln!(&stderr.clone().without_budget(), "jadebox: write error: {}", e);
            st = 1;
        }
    }
    st
}

/// Best-effort recovery of a function's source text (for state snapshots).
fn function_source(src: &str, name: &str) -> String {
    // Find `name()` or `function name` and take text up to the matching closing brace/paren.
    let candidates = [format!("{}()", name), format!("{} ()", name), format!("function {}", name)];
    for c in candidates.iter() {
        if let Some(start) = src.find(c.as_str()) {
            let rest = &src[start..];
            if let Some(open) = rest[c.len()..].find(['{', '(']).map(|i| i + c.len()) {
                let (o, cl) = if rest.as_bytes()[open] == b'{' { ('{', '}') } else { ('(', ')') };
                let mut depth = 0;
                for (i, ch) in rest[open..].char_indices() {
                    if ch == o {
                        depth += 1;
                    } else if ch == cl {
                        depth -= 1;
                        if depth == 0 {
                            return rest[..open + i + 1].to_string();
                        }
                    }
                }
            }
        }
    }
    String::new()
}

/// Quote a string for re-use as shell input.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

impl Output {
    /// A clone that ignores the budget (so abort messages can still be written).
    pub fn without_budget(self) -> Output {
        let mut o = self;
        o.clear_budget();
        o
    }
}
