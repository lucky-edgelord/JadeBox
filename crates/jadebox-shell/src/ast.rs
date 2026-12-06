//! Shell syntax tree.

use std::sync::{Arc, OnceLock};

pub type Script = Vec<ListItem>;

#[derive(Debug, Clone)]
pub struct ListItem {
    pub and_or: AndOr,
    /// `cmd &`. JadeBox has no job control: background items run to completion in order.
    pub background: bool,
}

#[derive(Debug, Clone)]
pub struct AndOr {
    pub first: Pipeline,
    pub rest: Vec<(Connector, Pipeline)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connector {
    And,
    Or,
}

#[derive(Debug, Clone)]
pub struct Pipeline {
    pub negate: bool,
    pub cmds: Vec<Cmd>,
}

#[derive(Debug, Clone)]
pub enum Cmd {
    Simple(SimpleCmd),
    Compound(Compound, Vec<Redirect>),
    FuncDef(String, Arc<Cmd>),
}

#[derive(Debug, Clone, Default)]
pub struct SimpleCmd {
    pub assigns: Vec<(String, Word, bool)>, // name, value, append (+=)
    pub words: Vec<Word>,
    pub redirects: Vec<Redirect>,
}

#[derive(Debug, Clone)]
pub enum Compound {
    Brace(Script),
    Subshell(Script),
    If { branches: Vec<(Script, Script)>, else_: Option<Script> },
    For { var: String, items: Option<Vec<Word>>, body: Script },
    ForArith { init: String, cond: String, step: String, body: Script },
    While { cond: Script, body: Script, until: bool },
    Case { word: Word, arms: Vec<CaseArm> },
    Cond(CondExpr),
    Arith(String),
}

#[derive(Debug, Clone)]
pub struct CaseArm {
    pub patterns: Vec<Word>,
    pub body: Script,
    /// `;&` falls through into the next arm's body.
    pub fallthrough: bool,
}

#[derive(Debug, Clone)]
pub enum CondExpr {
    Not(Box<CondExpr>),
    And(Box<CondExpr>, Box<CondExpr>),
    Or(Box<CondExpr>, Box<CondExpr>),
    Unary(String, Word),
    Binary(Word, String, Word),
    Word(Word),
}

#[derive(Debug, Clone)]
pub struct Redirect {
    pub fd: Option<u32>,
    pub op: RedirOp,
    pub target: RedirTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirOp {
    In,        // <
    Out,       // >  and >|
    Append,    // >>
    DupOut,    // >&
    DupIn,     // <&
    ReadWrite, // <>
    OutErr,    // &>
    AppendErr, // &>>
    HereDoc,   // << / <<-
    HereStr,   // <<<
}

#[derive(Debug, Clone)]
pub enum RedirTarget {
    Word(Word),
    HereDoc(Arc<OnceLock<Word>>),
}

pub type Word = Vec<WordPart>;

#[derive(Debug, Clone)]
pub enum WordPart {
    /// Unquoted literal text (subject to globbing and brace expansion).
    Lit(String),
    /// Quoted literal text ('...', \x, or literal text inside "...").
    QLit(String),
    /// "..." — contents are expanded but never split or globbed.
    DQuoted(Vec<WordPart>),
    Param(ParamExp),
    CmdSub(Arc<Script>),
    Arith(String),
    /// `~` at the start of a word (only the bare form, meaning $HOME).
    Tilde,
}

#[derive(Debug, Clone)]
pub struct ParamExp {
    pub name: String,
    pub op: ParamOp,
}

#[derive(Debug, Clone)]
pub enum ParamOp {
    Plain,
    Length,
    /// `-` / `:-`
    Default { colon: bool, word: Word },
    /// `=` / `:=`
    Assign { colon: bool, word: Word },
    /// `?` / `:?`
    Error { colon: bool, word: Word },
    /// `+` / `:+`
    Alt { colon: bool, word: Word },
    TrimPrefix { longest: bool, pattern: Word },
    TrimSuffix { longest: bool, pattern: Word },
    Replace { all: bool, anchor: Anchor, pattern: Word, with: Word },
    Substring { offset: String, length: Option<String> },
    Case { upper: bool, all: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    None,
    Start,
    End,
}

/// Render a word back to approximate source text (used by `set -x` and errors).
pub fn word_to_source(w: &Word) -> String {
    let mut s = String::new();
    for p in w {
        match p {
            WordPart::Lit(t) => s.push_str(t),
            WordPart::QLit(t) => {
                s.push('\'');
                s.push_str(t);
                s.push('\'');
            }
            WordPart::DQuoted(ps) => {
                s.push('"');
                s.push_str(&word_to_source(ps));
                s.push('"');
            }
            WordPart::Param(p) => {
                s.push_str("${");
                s.push_str(&p.name);
                s.push('}');
            }
            WordPart::CmdSub(_) => s.push_str("$(...)"),
            WordPart::Arith(a) => {
                s.push_str("$((");
                s.push_str(a);
                s.push_str("))");
            }
            WordPart::Tilde => s.push('~'),
        }
    }
    s
}
