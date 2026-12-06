use jadebox_shell::{CommandEntry, NoHost, Registry, Runtime, Shell, ShellLimits};
use jadebox_vfs::{MemFs, Mount, MountTable};
use std::collections::BTreeMap;
use std::sync::Arc;

fn sh() -> Shell {
    let fs = Arc::new(MountTable::new());
    fs.mount(Mount { path: "/".into(), fs: Arc::new(MemFs::default()), read_only: false, pool: "memory".into(), label: "root".into() }).unwrap();
    let mut reg = Registry::new();
    for name in crate::pack("all").unwrap() {
        reg.insert(CommandEntry::new(name, &format!("builtin:{}", name), crate::get(name).unwrap()));
    }
    let rt = Runtime::new(fs, reg, ShellLimits { cpus: 4, ..Default::default() }, Arc::new(NoHost));
    let mut s = Shell::new(rt, "/", &BTreeMap::new());
    s.run("mkdir -p /w && cd /w", b"");
    s
}

fn ok(s: &mut Shell, src: &str) -> String {
    let r = s.run(src, b"");
    assert_eq!(r.exit_code, 0, "{} => stderr: {}", src, r.stderr);
    r.stdout
}

#[test]
fn text_tools() {
    let mut s = sh();
    ok(&mut s, "printf 'b 2\\na 10\\nc 1\\na 10\\n' > d.txt");
    assert_eq!(ok(&mut s, "sort d.txt | uniq -c | sort -rn | head -1"), "      2 a 10\n");
    assert_eq!(ok(&mut s, "sort -k2 -n d.txt | head -n 1"), "c 1\n");
    assert_eq!(ok(&mut s, "wc -l < d.txt"), "4\n");
    assert_eq!(ok(&mut s, "wc -l d.txt"), "4 d.txt\n");
    assert_eq!(ok(&mut s, "cut -d' ' -f2 d.txt | tr '\\n' ,"), "2,10,1,10,");
    assert_eq!(ok(&mut s, "echo Hello | tr a-z A-Z"), "HELLO\n");
    assert_eq!(ok(&mut s, "tail -n 2 d.txt"), "c 1\na 10\n");
    assert_eq!(ok(&mut s, "seq 3 | tail -n +2"), "2\n3\n");
    assert_eq!(ok(&mut s, "printf '%-5s|%03d|%.2f\\n' ab 7 3.14159"), "ab   |007|3.14\n");
    assert_eq!(ok(&mut s, "echo -e 'a\\tb'"), "a\tb\n");
    assert_eq!(ok(&mut s, "echo hi | base64 | base64 -d"), "hi\n");
}

#[test]
fn grep_and_sed() {
    let mut s = sh();
    ok(&mut s, "mkdir -p src && printf 'fn main() {}\\nlet x = 1;\\n// TODO fix\\n' > src/main.rs && echo 'TODO: docs' > README");
    assert_eq!(ok(&mut s, "grep -rn TODO ."), "./README:1:TODO: docs\n./src/main.rs:3:// TODO fix\n");
    assert_eq!(ok(&mut s, "grep -c 'let' src/main.rs"), "1\n");
    assert_eq!(s.run("grep -q nothing README", b"").exit_code, 1);
    assert_eq!(ok(&mut s, "grep -E 'fn|let' src/main.rs | wc -l"), "2\n");
    assert_eq!(ok(&mut s, "echo 'a(b)' | grep 'a(b)'"), "a(b)\n");
    assert_eq!(ok(&mut s, "grep -o '[0-9]' src/main.rs"), "1\n");
    assert_eq!(ok(&mut s, "echo hello world | sed 's/o/0/g'"), "hell0 w0rld\n");
    assert_eq!(ok(&mut s, "echo hello | sed -E 's/(h)(e)/\\2\\1/'"), "ehllo\n");
    assert_eq!(ok(&mut s, "echo 'k=v' | sed 's/\\(.*\\)=\\(.*\\)/\\2=\\1/'"), "v=k\n");
    assert_eq!(ok(&mut s, "seq 5 | sed -n '2,4p'"), "2\n3\n4\n");
    assert_eq!(ok(&mut s, "seq 5 | sed '/3/d;$a end'"), "1\n2\n4\n5\nend\n");
    ok(&mut s, "sed -i 's/TODO/DONE/' src/main.rs");
    assert_eq!(ok(&mut s, "tail -1 src/main.rs"), "// DONE fix\n");
    ok(&mut s, "echo a > x; echo b > y");
    let r = s.run("diff x y", b"");
    assert_eq!(r.exit_code, 1);
    assert!(r.stdout.contains("-a\n+b\n"));
}

#[test]
fn file_tools() {
    let mut s = sh();
    ok(&mut s, "mkdir -p a/b/c && touch a/b/c/f.txt a/top.md && echo data > a/b/d.txt");
    assert_eq!(ok(&mut s, "find a -name '*.txt' | sort"), "a/b/c/f.txt\na/b/d.txt\n");
    assert_eq!(ok(&mut s, "find a -type d -maxdepth 1"), "a\na/b\n");
    assert_eq!(ok(&mut s, "ls a"), "b\ntop.md\n");
    ok(&mut s, "cp -r a z && mv z/top.md z/moved.md && rm -r z/b");
    assert_eq!(ok(&mut s, "ls z"), "moved.md\n");
    assert_eq!(s.run("rm z", b"").exit_code, 1);
    assert_eq!(s.run("rm /", b"").exit_code, 1);
    assert_eq!(ok(&mut s, "basename /x/y.tar.gz .gz; dirname /x/y; dirname y"), "y.tar\n/x\n.\n");
    assert_eq!(ok(&mut s, "[ -d a ] && test -f a/b/d.txt && echo yes"), "yes\n");
    assert_eq!(ok(&mut s, "chmod +x a/top.md && stat -c %a a/top.md"), "755\n");
    assert_eq!(ok(&mut s, "date -d @0 +%F_%T"), "1970-01-01_00:00:00\n");
    assert!(ok(&mut s, "df").contains("ram"));
}
