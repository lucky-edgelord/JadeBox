//! JadeBox standard plugin modules.
//!
//! Nothing here is installed automatically: a sandbox config lists the
//! commands it wants (`"builtin:grep"`) or whole packs (`"pack:coreutils"`).
//!
//! ```
//! let cmd = jadebox_commands::get("echo").unwrap();
//! assert_eq!(cmd.help().summary, "print arguments");
//! ```

mod fileops;
mod search;
mod sys;
mod text;
pub mod util;

use jadebox_shell::{Command, CommandContext, CommandHelp};
use std::sync::Arc;

type Run = fn(&mut CommandContext<'_>) -> i32;

/// A native plugin module.
pub struct Builtin {
    run: Run,
    help: CommandHelp,
}

impl Command for Builtin {
    fn run(&self, ctx: &mut CommandContext<'_>) -> i32 {
        (self.run)(ctx)
    }
    fn help(&self) -> CommandHelp {
        self.help.clone()
    }
}

/// (name, function, summary, usage)
pub const MODULES: &[(&str, Run, &str, &str)] = &[
    ("echo", text::echo, "print arguments", "echo [-neE] [ARG]..."),
    ("printf", text::printf, "format and print data", "printf FORMAT [ARG]..."),
    ("cat", text::cat, "concatenate files to stdout", "cat [-nbsE] [FILE]..."),
    ("head", text::head, "output the first lines of files", "head [-n N] [-c N] [FILE]..."),
    ("tail", text::tail, "output the last lines of files", "tail [-n N|+N] [-c N] [FILE]..."),
    ("wc", text::wc, "count lines, words and bytes", "wc [-lwcmL] [FILE]..."),
    ("sort", text::sort, "sort lines", "sort [-rnufb] [-k N] [-t SEP] [-o FILE] [FILE]..."),
    ("uniq", text::uniq, "report or omit repeated lines", "uniq [-cdui] [FILE]"),
    ("cut", text::cut, "select fields or characters from lines", "cut (-f LIST [-d DELIM] [-s] | -c LIST) [FILE]..."),
    ("tr", text::tr, "translate, squeeze or delete characters", "tr [-dsc] SET1 [SET2]"),
    ("tee", text::tee, "copy stdin to stdout and files", "tee [-a] [FILE]..."),
    ("seq", text::seq, "print a sequence of numbers", "seq [-w] [-s SEP] [FIRST [INC]] LAST"),
    ("rev", text::rev, "reverse characters of each line", "rev [FILE]..."),
    ("nl", text::nl, "number non-empty lines", "nl [FILE]..."),
    ("base64", text::base64, "base64 encode or decode", "base64 [-d] [FILE]"),
    ("grep", search::grep, "search for patterns", "grep [-ivnclLrEFowxqhH] [-A N] [-B N] [-C N] [-m N] [-e PAT]... PATTERN [FILE]..."),
    ("sed", search::sed, "stream editor (s, d, p, q, a, i, c, y, =; addresses and ranges)", "sed [-n] [-i] [-E] [-e SCRIPT]... [SCRIPT] [FILE]..."),
    ("diff", search::diff, "compare files line by line (unified format)", "diff [-u] [-q] [-N] [-U N] FILE1 FILE2"),
    ("pwd", fileops::pwd, "print the working directory", "pwd"),
    ("ls", fileops::ls, "list directory contents", "ls [-laA1RdhFt] [PATH]..."),
    ("mkdir", fileops::mkdir, "make directories", "mkdir [-p] [-m MODE] DIR..."),
    ("rmdir", fileops::rmdir, "remove empty directories", "rmdir DIR..."),
    ("rm", fileops::rm, "remove files or directories", "rm [-rfv] PATH..."),
    ("cp", fileops::cp, "copy files and directories", "cp [-rnv] SRC... DEST"),
    ("mv", fileops::mv, "move or rename files", "mv [-nv] SRC... DEST"),
    ("touch", fileops::touch, "create files or update their timestamps", "touch [-c] FILE..."),
    ("chmod", fileops::chmod, "change permission bits", "chmod MODE FILE..."),
    ("stat", fileops::stat, "show file metadata", "stat [-c FORMAT] FILE..."),
    ("find", fileops::find, "search for files", "find [PATH]... [-name P] [-iname P] [-path P] [-type f|d] [-maxdepth N] [-mindepth N] [-size [+-]N[kMG]] [-empty] [! EXPR]"),
    ("du", fileops::du, "estimate space usage", "du [-shac] [-d N] [PATH]..."),
    ("df", fileops::df, "show mounted drives and their usage", "df [-h]"),
    ("basename", fileops::basename, "strip directory and suffix", "basename PATH [SUFFIX]"),
    ("dirname", fileops::dirname, "strip the last path component", "dirname PATH..."),
    ("realpath", fileops::realpath, "print the resolved absolute path", "realpath [-e] PATH..."),
    ("env", sys::env, "print the environment", "env"),
    ("test", sys::test, "evaluate a conditional expression", "test EXPR"),
    ("[", sys::bracket, "evaluate a conditional expression", "[ EXPR ]"),
    ("date", sys::date, "print the date (UTC, from the host clock)", "date [-uIR] [-d @EPOCH] [+FORMAT]"),
    ("sleep", sys::sleep, "pause for a number of seconds", "sleep SECONDS[smh]..."),
];

/// Named bundles of modules.
pub const PACKS: &[(&str, &[&str])] = &[
    (
        "coreutils",
        &[
            "echo", "printf", "cat", "head", "tail", "wc", "sort", "uniq", "cut", "tr", "tee", "seq", "rev", "nl", "base64", "pwd", "ls", "mkdir", "rmdir", "rm",
            "cp", "mv", "touch", "chmod", "stat", "find", "du", "df", "basename", "dirname", "realpath", "env", "test", "[", "date", "sleep",
        ],
    ),
    ("text", &["grep", "sed", "diff"]),
    ("readonly", &["echo", "printf", "cat", "head", "tail", "wc", "sort", "uniq", "cut", "tr", "pwd", "ls", "stat", "find", "du", "df", "grep", "diff", "test", "["]),
];

/// Look up a native module by name.
pub fn get(name: &str) -> Option<Arc<dyn Command>> {
    MODULES.iter().find(|m| m.0 == name).map(|m| Arc::new(Builtin { run: m.1, help: CommandHelp::new(m.2, m.3) }) as Arc<dyn Command>)
}

/// Names in a pack (`all` = every module).
pub fn pack(name: &str) -> Option<Vec<&'static str>> {
    if name == "all" {
        return Some(MODULES.iter().map(|m| m.0).collect());
    }
    PACKS.iter().find(|p| p.0 == name).map(|p| p.1.to_vec())
}

#[cfg(test)]
mod tests;
