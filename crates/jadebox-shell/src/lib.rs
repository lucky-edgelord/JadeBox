//! JadeBox shell language: a practical POSIX sh / Bash subset that runs on a
//! virtual filesystem. The shell starts with **no commands**: everything other
//! than the language intrinsics (see [`intrinsics::NAMES`]) is a plugin
//! [`Command`] registered in a [`Registry`].

pub mod arith;
pub mod ast;
pub mod command;
mod expand;
pub mod glob;
pub mod interp;
pub mod intrinsics;
pub mod io;
pub mod parser;
pub mod testexpr;

pub use command::{
    command_fn, Command, CommandContext, CommandEntry, CommandHelp, CommandInfo, FnCommand, FsView, HostServices, NoHost, Registry,
};
pub use interp::{CommandStat, RunOutput, Runtime, SavedShell, Shell, ShellLimits, ShellOpts, Var};
pub use io::{Abort, Budget};
pub use parser::{parse, ParseError};

#[cfg(test)]
mod tests;
