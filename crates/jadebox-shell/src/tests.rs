//! Behavioral tests for the interpreter, using tiny inline plugin commands.

use crate::command::{command_fn, CommandEntry, NoHost, Registry};
use crate::interp::{Runtime, Shell, ShellLimits};
use jadebox_vfs::{MemFs, Mount, MountTable, Vfs};
use std::collections::BTreeMap;

use std::sync::Arc;

fn registry() -> Registry {
    let mut r = Registry::new();
    r.insert(CommandEntry::new(
        "echo",
        "test:echo",
        command_fn("print", "echo [args]", |ctx| {
            let a = ctx.args().join(" ");
            let _ = writeln!(ctx.stdout, "{}", a);
            0
        }),
    ));
    r.insert(CommandEntry::new(
        "cat",
        "test:cat",
        command_fn("concat", "cat [files]", |ctx| {
            if ctx.args().is_empty() {
                let mut b = Vec::new();
                let _ = ctx.stdin.read_to_end(&mut b);
                let _ = ctx.stdout.write_all(&b);
                return 0;
            }
            for f in ctx.args().to_vec() {
                let p = ctx.path(&f).unwrap();
                match ctx.fs.read(&p) {
                    Ok(b) => {
                        let _ = ctx.stdout.write_all(&b);
                    }
                    Err(e) => return ctx.fail(e),
                }
            }
            0
        }),
    ));
    r.insert(CommandEntry::new(
        "yes",
        "test:yes",
        command_fn("repeat y", "yes", |ctx| {
            loop {
                if ctx.stdout.write_all(b"y\n").is_err() {
                    return 0;
                }
            }
        }),
    ));
    r.insert(CommandEntry::new(
        "head1",
        "test:head1",
        command_fn("first line", "head1", |ctx| {
            let mut b = [0u8; 1];
            let mut line = Vec::new();
            while let Ok(1) = ctx.stdin.read(&mut b) {
                line.push(b[0]);
                if b[0] == b'\n' {
                    break;
                }
            }
            let _ = ctx.stdout.write_all(&line);
            0
        }),
    ));
    r.insert(CommandEntry::new("panic", "test:panic", command_fn("crash", "", |_| panic!("boom"))));
    r
}

fn shell_with(limits: ShellLimits) -> Shell {
    let fs = Arc::new(MountTable::new());
    fs.mount(Mount { path: "/".into(), fs: Arc::new(MemFs::default()), read_only: false, pool: "memory".into(), label: "root".into() }).unwrap();
    fs.mkdir("/work", false).unwrap();
    let rt = Runtime::new(fs, registry(), limits, Arc::new(NoHost));
    let mut env = BTreeMap::new();
    env.insert("HOME".to_string(), "/work".to_string());
    Shell::new(rt, "/work", &env)
}

fn sh() -> Shell {
    shell_with(ShellLimits::default())
}

fn out(s: &mut Shell, src: &str) -> String {
    let r = s.run(src, b"");
    assert!(r.aborted.is_none(), "aborted: {:?} stderr={}", r.aborted, r.stderr);
    r.stdout
}

#[test]
fn empty_shell_has_no_commands() {
    let fs = Arc::new(MountTable::new());
    fs.mount(Mount { path: "/".into(), fs: Arc::new(MemFs::default()), read_only: false, pool: "memory".into(), label: "r".into() }).unwrap();
    let rt = Runtime::new(fs, Registry::new(), ShellLimits::default(), Arc::new(NoHost));
    let mut s = Shell::new(rt, "/", &BTreeMap::new());
    let r = s.run("echo hi", b"");
    assert_eq!(r.exit_code, 127);
    assert!(r.stderr.contains("echo: command not found"));
    // Intrinsics still work.
    assert_eq!(s.run("x=1; [[ $x == 1 ]]", b"").exit_code, 0);
}

#[test]
fn variables_and_quoting() {
    let mut s = sh();
    assert_eq!(out(&mut s, "x='a  b'; echo $x; echo \"$x\""), "a b\na  b\n");
    assert_eq!(out(&mut s, "echo '$x' \"\\$x\" $'tab\\there'"), "$x $x tab\there\n");
    assert_eq!(out(&mut s, "echo ${y:-def} ${y-u} ${#x} ${x:+alt}"), "def u 4 alt\n");
    assert_eq!(out(&mut s, "f=archive.tar.gz; echo ${f%.*} ${f%%.*} ${f#*.} ${f##*.}"), "archive.tar archive tar.gz gz\n");
    assert_eq!(out(&mut s, "p=a/b/c; echo ${p//\\//-} ${p/b/X} ${p:2:3} ${p: -1} ${p^^}"), "a-b-c a/X/c b/c c A/B/C\n");
    assert_eq!(out(&mut s, "echo ~ ~/x"), "/work /work/x\n");
}

#[test]
fn persistent_state_across_calls() {
    let mut s = sh();
    out(&mut s, "export A=1; cd /; f() { echo fn $1; }");
    assert_eq!(out(&mut s, "echo $A $PWD; f x"), "1 /\nfn x\n");
}

#[test]
fn arithmetic_and_loops() {
    let mut s = sh();
    assert_eq!(out(&mut s, "echo $((2+3*4)) $(( (2+3)*4 ))"), "14 20\n");
    assert_eq!(out(&mut s, "for i in 1 2 3; do echo -$i; done"), "-1\n-2\n-3\n");
    assert_eq!(out(&mut s, "for ((i=0;i<3;i++)); do echo $i; done"), "0\n1\n2\n");
    assert_eq!(out(&mut s, "n=0; while [[ $n -lt 3 ]]; do n=$((n+1)); done; echo $n"), "3\n");
    assert_eq!(out(&mut s, "for i in 1 2 3 4; do [[ $i == 2 ]] && continue; [[ $i == 4 ]] && break; echo $i; done"), "1\n3\n");
    assert_eq!(out(&mut s, "x=5; (( x > 3 )) && echo big; let 'y=x*2'; echo $y"), "big\n10\n");
    assert_eq!(out(&mut s, "echo {a,b}{1..2}"), "a1 a2 b1 b2\n");
}

#[test]
fn conditionals_and_case() {
    let mut s = sh();
    assert_eq!(out(&mut s, "if false; then echo a; elif true; then echo b; else echo c; fi"), "b\n");
    assert_eq!(out(&mut s, "case foo.rs in *.py) echo py;; *.rs|*.c) echo native;; esac"), "native\n");
    assert_eq!(out(&mut s, "v=abc123; [[ $v =~ ^([a-z]+)([0-9]+)$ ]] && echo $BASH_REMATCH_1-$BASH_REMATCH_2"), "abc-123\n");
    assert_eq!(out(&mut s, "true && echo y || echo n; false && echo y || echo n"), "y\nn\n");
    assert_eq!(out(&mut s, "! false && echo negated"), "negated\n");
}

#[test]
fn functions_locals_return() {
    let mut s = sh();
    let src = "x=global; f() { local x=inner; echo $x; return 3; }; f; echo $? $x";
    assert_eq!(out(&mut s, src), "inner\n3 global\n");
    assert_eq!(out(&mut s, "g() { echo $# $@; }; g a 'b c'"), "2 a b c\n");
    let r = s.run("r() { r; }; r", b"");
    assert!(r.stderr.contains("maximum function nesting"));
}

#[test]
fn redirections_and_heredocs() {
    let mut s = sh();
    out(&mut s, "echo hello > f.txt; echo world >> f.txt");
    assert_eq!(out(&mut s, "cat f.txt"), "hello\nworld\n");
    assert_eq!(out(&mut s, "cat < f.txt | cat"), "hello\nworld\n");
    let r = s.run("cat missing 2>&1", b"");
    assert!(r.stdout.contains("no such file"));
    assert_eq!(s.run("cat missing 2>/dev/null", b"").stderr, "");
    assert_eq!(out(&mut s, "name=Jade; cat <<EOF\nhi $name\nEOF"), "hi Jade\n");
    assert_eq!(out(&mut s, "cat <<'EOF'\nhi $name\nEOF"), "hi $name\n");
    assert_eq!(out(&mut s, "cat <<< \"here string\""), "here string\n");
    out(&mut s, "{ echo a; echo b; } > g.txt");
    assert_eq!(out(&mut s, "cat g.txt"), "a\nb\n");
    assert_eq!(s.run("echo x > /nope/dir/f", b"").exit_code, 1);
}

#[test]
fn command_substitution_and_globs() {
    let mut s = sh();
    out(&mut s, "echo 1 > a.rs; echo 2 > b.rs; echo 3 > c.txt");
    assert_eq!(out(&mut s, "echo *.rs"), "a.rs b.rs\n");
    assert_eq!(out(&mut s, "echo /work/*.txt"), "/work/c.txt\n");
    assert_eq!(out(&mut s, "echo *.none"), "*.none\n");
    assert_eq!(out(&mut s, "echo \"*.rs\""), "*.rs\n");
    assert_eq!(out(&mut s, "x=$(cat a.rs b.rs); echo $x; echo \"$(echo nested $(echo deep))\""), "1 2\nnested deep\n");
}

#[test]
fn pipelines_buffered_and_concurrent() {
    // cpus = 1: stage-by-stage buffered.
    let mut s = sh();
    assert_eq!(out(&mut s, "echo a | cat | cat"), "a\n");
    // cpus = 4: concurrent stages with streaming pipes; infinite producers terminate.
    let mut c = shell_with(ShellLimits { cpus: 4, ..Default::default() });
    assert_eq!(out(&mut c, "yes | head1"), "y\n");
    assert_eq!(out(&mut c, "echo a | cat | cat | cat"), "a\n");
    out(&mut c, "set -o pipefail");
    assert_eq!(c.run("false | cat", b"").exit_code, 1);
}

#[test]
fn errexit_and_nounset() {
    let mut s = sh();
    let r = s.run("set -e; echo a; false; echo b", b"");
    assert_eq!((r.stdout.as_str(), r.exit_code), ("a\n", 1));
    let r = s.run("set +e; set -u; echo $undefined_var; echo after", b"");
    assert!(r.stderr.contains("unbound variable"));
    assert_eq!(r.stdout, "");
    out(&mut s, "set +u");
    let r = s.run("set -e; if false; then :; fi; false || true; echo survived", b"");
    assert_eq!(r.stdout, "survived\n");
    out(&mut s, "set +e");
}

#[test]
fn read_intrinsic() {
    let mut s = sh();
    let r = s.run("while read -r a b; do echo \"[$a|$b]\"; done", b"one two three\nfour\n");
    assert_eq!(r.stdout, "[one|two three]\n[four|]\n");
    let r = s.run("IFS=, read -r x y; echo $y", b"1,2\n");
    assert_eq!(r.stdout, "2\n");
}

#[test]
fn failures_and_output_cap() {
    let mut p = sh();
    let r = p.run("panic; echo after $?", b"");
    assert!(r.stderr.contains("plugin crashed"));
    assert_eq!(r.stdout, "after 126\n");

    let r = p.run("echo 'unterminated", b"");
    assert_eq!(r.exit_code, 2);
    assert!(r.stderr.contains("unterminated"));

    let mut o = shell_with(ShellLimits { max_output_bytes: 10, ..Default::default() });
    let r = o.run("echo 0123456789abcdef", b"");
    assert!(r.stdout_truncated);
    assert_eq!(r.stdout.len(), 10);
}

#[test]
fn exit_trap_and_eval() {
    let mut s = sh();
    assert_eq!(out(&mut s, "trap 'echo bye' EXIT; echo hi"), "hi\nbye\n");
    assert_eq!(out(&mut s, "cmd='echo from eval'; eval \"$cmd\""), "from eval\n");
    out(&mut s, "echo 'echo sourced $1' > s.sh");
    assert_eq!(out(&mut s, "source s.sh arg"), "sourced arg\n");
    assert_eq!(out(&mut s, "command -v echo; command -v nope || echo missing; type cd"), "echo\nmissing\ncd is a shell intrinsic\n");
}

#[test]
fn save_restore_state() {
    let mut s = sh();
    out(&mut s, "cd /; X=9; greet() { echo hello $1; }");
    let saved = s.save();
    let mut t = sh();
    t.restore(&saved);
    assert_eq!(out(&mut t, "echo $X $PWD; greet you"), "9 /\nhello you\n");
}

#[test]
fn cancellation() {
    let mut s = shell_with(ShellLimits { cpus: 2, ..Default::default() });
    let flag = s.cancel_handle();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let r = s.run("while true; do :; done", b"");
    t.join().unwrap();
    assert_eq!(r.aborted, Some(crate::Abort::Cancelled));
    assert_eq!(r.exit_code, 130);
    assert_eq!(out(&mut s, "echo still usable"), "still usable\n");
}

#[test]
fn random_is_deterministic() {
    let mut a = sh();
    let mut b = sh();
    assert_eq!(out(&mut a, "echo $RANDOM $RANDOM"), out(&mut b, "echo $RANDOM $RANDOM"));
}

