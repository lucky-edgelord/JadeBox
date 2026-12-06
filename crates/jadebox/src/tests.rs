use crate::tools::*;
use crate::{Config, Sandbox};
use jadebox_shell::command_fn;
use serde_json::json;
use std::sync::Arc;

fn sb(cfg: serde_json::Value) -> Sandbox {
    Sandbox::from_json(&cfg.to_string()).unwrap()
}

fn bash(s: &Sandbox, cmd: &str) -> BashOutput {
    s.bash(BashInput { command: cmd.into(), stdin: None }).unwrap()
}

#[test]
fn starts_empty_until_configured() {
    let s = sb(json!({}));
    let r = bash(&s, "ls");
    assert_eq!(r.exit_code, 127);
    let s = sb(json!({"shell": {"commands": ["builtin:echo", {"name": "list", "source": "builtin:ls"}]}}));
    assert_eq!(bash(&s, "echo ok").stdout, "ok\n");
    assert_eq!(bash(&s, "list /").exit_code, 0);
    assert_eq!(bash(&s, "ls").exit_code, 127);
    let names: Vec<_> = s.status().shell.commands.into_iter().map(|c| c.name).collect();
    assert_eq!(names, vec!["echo", "list"]);
}

#[test]
fn file_tools_round_trip() {
    let s = sb(json!({"shell": {"cwd": "/work"}}));
    let w = s.write(WriteInput { path: "src/a.txt".into(), content: "one\ntwo\nthree\n".into(), encoding: None, append: false, create_parents: true }).unwrap();
    assert!(w.created);
    assert_eq!(w.path, "/work/src/a.txt");
    let r = s.read(ReadInput { path: "src/a.txt".into(), offset: Some(2), limit: Some(1), line_numbers: true }).unwrap();
    assert_eq!(r.content, "     2\ttwo\n");
    assert!(r.truncated);
    assert_eq!(r.total_lines, 3);
    let e = s.edit(EditInput { path: "src/a.txt".into(), old_string: "two".into(), new_string: "TWO".into(), replace_all: false }).unwrap();
    assert!(e.diff.contains("-two\n+TWO"));
    let err = s.edit(EditInput { path: "src/a.txt".into(), old_string: "missing".into(), new_string: "x".into(), replace_all: false }).unwrap_err();
    assert_eq!(err.code, "no_match");
    s.write(WriteInput { path: "dup".into(), content: "x x x".into(), encoding: None, append: false, create_parents: true }).unwrap();
    let err = s.edit(EditInput { path: "dup".into(), old_string: "x".into(), new_string: "y".into(), replace_all: false }).unwrap_err();
    assert_eq!(err.code, "ambiguous_match");
    assert_eq!(s.edit(EditInput { path: "dup".into(), old_string: "x".into(), new_string: "y".into(), replace_all: true }).unwrap().replacements, 3);
    s.edit(EditInput { path: "new.md".into(), old_string: "".into(), new_string: "# hi".into(), replace_all: false }).unwrap();
    assert_eq!(s.read(ReadInput { path: "new.md".into(), offset: None, limit: None, line_numbers: false }).unwrap().content, "# hi");
    s.write(WriteInput { path: "bin".into(), content: "AP8=".into(), encoding: Some("base64".into()), append: false, create_parents: true }).unwrap();
    let r = s.read(ReadInput { path: "bin".into(), offset: None, limit: None, line_numbers: false }).unwrap();
    assert_eq!((r.encoding.as_str(), r.content.as_str()), ("base64", "AP8="));
    assert!(s.delete(DeleteInput { path: "src".into(), recursive: false, force: false }).is_err());
    assert!(s.delete(DeleteInput { path: "src".into(), recursive: true, force: false }).unwrap().deleted);
    assert!(!s.delete(DeleteInput { path: "src".into(), recursive: true, force: true }).unwrap().deleted);
    assert_eq!(s.delete(DeleteInput { path: "/".into(), recursive: true, force: false }).unwrap_err().code, "permission_denied");
}

#[test]
fn disabled_tools_and_specs() {
    let s = sb(json!({"tools": {"delete": false, "bash": false}}));
    let names: Vec<_> = s.tool_specs().into_iter().map(|t| t.name).collect();
    assert_eq!(names, vec!["read", "write", "edit", "status"]);
    assert_eq!(s.call("bash", json!({"command": "x"})).unwrap_err().code, "tool_disabled");
    assert_eq!(s.call("nope", json!({})).unwrap_err().code, "unknown_tool");
    assert_eq!(s.call("read", json!({"pth": "x"})).unwrap_err().code, "invalid_input");
    let spec = s.tool_specs().into_iter().find(|t| t.name == "edit").unwrap();
    assert!(spec.input_schema.to_string().contains("old_string"));
}

#[test]
fn web_tools_need_enable_handler_and_policy() {
    let cfg = json!({"tools": {"web_fetch": {"enabled": true, "allowed_domains": ["example.com"], "max_response_bytes": 5}, "http_request": {"enabled": true, "allowed_methods": ["GET"]}}});
    let s = Sandbox::builder(Config::from_json(&cfg.to_string()).unwrap())
        .tool("web_fetch", |input: serde_json::Value| Ok(json!({"url": input["url"], "status": 200, "content_type": "text/plain", "content": "hello world"})))
        .build()
        .unwrap();
    let out = s.call("web_fetch", json!({"url": "https://docs.example.com/x", "save_to": "/page.txt"})).unwrap();
    assert_eq!(out["content"], "hello");
    assert_eq!(out["truncated"], true);
    assert_eq!(s.read(ReadInput { path: "/page.txt".into(), offset: None, limit: None, line_numbers: false }).unwrap().content, "hello");
    assert_eq!(s.call("web_fetch", json!({"url": "https://evil.com"})).unwrap_err().code, "policy_denied");
    assert_eq!(s.call("http_request", json!({"url": "https://a.com", "method": "POST"})).unwrap_err().code, "policy_denied");
    assert_eq!(s.call("http_request", json!({"url": "https://a.com"})).unwrap_err().code, "not_implemented");
    assert_eq!(s.call("web_search", json!({"query": "x"})).unwrap_err().code, "tool_disabled");
    assert_eq!(s.status().tools.missing_handlers, vec!["http_request"]);
}

#[test]
fn host_commands_and_plugin_tool_access() {
    let cfg = Config::from_json(r#"{"tools": {"http_request": {"enabled": true}}, "shell": {"commands": [{"name": "sensor", "source": "host:sensor", "tools": ["http_request"]}, "host:plain"]}}"#).unwrap();
    let s = Sandbox::builder(cfg)
        .tool("http_request", |_| Ok(json!({"status": 200, "body": "42"})))
        .command(
            "sensor",
            command_fn("read a sensor", "sensor", |ctx| {
                let r = ctx.call_tool("http_request", json!({"url": "http://device.local/temp"})).unwrap();
                let _ = writeln!(ctx.stdout, "temp={}", r["body"].as_str().unwrap());
                0
            }),
        )
        .command(
            "plain",
            command_fn("no tools", "plain", |ctx| match ctx.call_tool("http_request", json!({"url": "http://x"})) {
                Ok(_) => 0,
                Err(e) => ctx.fail(e),
            }),
        )
        .build()
        .unwrap();
    assert_eq!(bash(&s, "sensor").stdout, "temp=42\n");
    let r = bash(&s, "plain");
    assert_eq!(r.exit_code, 1);
    assert!(r.stderr.contains("not allowed to call tool"));
    assert!(Sandbox::from_json(r#"{"shell": {"commands": ["host:missing"]}}"#).is_err());
}

#[test]
fn resource_limits() {
    let s = sb(json!({"resources": {"memory_mb": 1, "max_file_size_mb": 1, "max_inodes": 5}, "shell": {"commands": ["pack:coreutils"]}}));
    let big = "x".repeat(2 * 1024 * 1024);
    let err = s.write(WriteInput { path: "/big".into(), content: big, encoding: None, append: false, create_parents: true }).unwrap_err();
    assert_eq!(err.code, "quota_exceeded");
    let r = bash(&s, "for i in 1 2 3 4 5 6 7; do touch f$i; done");
    assert_ne!(r.exit_code, 0);
    assert!(r.stderr.contains("quota exceeded"), "{}", r.stderr);
    let st = s.status();
    assert_eq!(st.resources.inodes.used, 5);
    assert_eq!(st.resources.memory.limit, Some(1024 * 1024));
}

#[test]
fn seeds_mounts_overlay_and_readonly() {
    let s = sb(json!({
        "filesystem": {"mounts": [
            {"path": "/", "type": "ram", "files": {"etc/motd": "welcome", "bin": {"dir": true}}},
            {"path": "/base", "type": "overlay", "lower": {"type": "ram", "files": {"keep.txt": "lower", "gone.txt": "bye"}}},
            {"path": "/ro", "type": "ram", "read_only": true, "files": {"r.txt": "r"}}
        ]},
        "shell": {"commands": ["pack:coreutils"]}
    }));
    assert_eq!(bash(&s, "cat /etc/motd").stdout, "welcome");
    assert_eq!(bash(&s, "echo new > /base/keep.txt; rm /base/gone.txt; ls /base; cat /base/keep.txt").stdout, "keep.txt\nnew\n");
    let r = bash(&s, "echo x > /ro/r.txt");
    assert!(r.stderr.contains("read-only"));
    let names: Vec<_> = s.status().mounts.into_iter().map(|m| (m.path, m.kind)).collect();
    assert_eq!(names, vec![("/".into(), "ram".into()), ("/base".into(), "overlay".into()), ("/ro".into(), "ram".into())]);
    // Snapshot/restore keeps overlay deletions.
    let snap = s.snapshot().unwrap();
    let t = Sandbox::from_snapshot(&snap, Default::default()).unwrap();
    assert_eq!(bash(&t, "ls /base; cat /base/keep.txt").stdout, "keep.txt\nnew\n");
}

#[test]
fn fork_reset_snapshot_for_training() {
    let s = sb(json!({"determinism": {"clock_ms": 1000, "random_seed": 3}, "shell": {"commands": ["pack:coreutils"], "cwd": "/w"}}));
    bash(&s, "echo base > f; X=1; f() { echo fn; }");
    let fork = s.fork().unwrap();
    bash(&fork, "echo changed > f; cd /; X=2");
    assert_eq!(bash(&s, "cat f; echo $X $PWD; f").stdout, "base\n1 /w\nfn\n");
    assert_eq!(bash(&fork, "cat /w/f; echo $X $PWD; f").stdout, "changed\n2 /\nfn\n");
    // Reset returns to creation state.
    s.reset().unwrap();
    let r = bash(&s, "cat f; echo \"[$X]\"");
    assert_eq!(r.stdout, "[]\n");
    // Deterministic episodes: same config => identical outputs (time, random).
    let a = sb(json!({"determinism": {"clock_ms": 1000, "random_seed": 3}, "shell": {"commands": ["pack:coreutils"]}}));
    let b = sb(json!({"determinism": {"clock_ms": 1000, "random_seed": 3}, "shell": {"commands": ["pack:coreutils"]}}));
    let cmd = "touch t; echo $RANDOM; date +%s; ls -l t";
    assert_eq!(bash(&a, cmd).stdout, bash(&b, cmd).stdout);
    // Snapshots serialize to JSON and back.
    let snap = s.snapshot().unwrap();
    let back = crate::SandboxSnapshot::from_json(&snap.to_json()).unwrap();
    assert_eq!(back, snap);
}

#[test]
fn json_drive_persists() {
    let dir = std::env::temp_dir().join(format!("jadebox-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("state.json");
    let cfg = json!({"filesystem": {"mounts": [{"path": "/state", "type": "json", "source": file.to_str().unwrap(), "flush": "on_write"}]}});
    {
        let s = sb(cfg.clone());
        s.write(WriteInput { path: "/state/notes.md".into(), content: "# remember\n".into(), encoding: None, append: false, create_parents: true }).unwrap();
    }
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"encoding\": \"utf8\"") && text.contains("# remember"));
    let s = sb(cfg);
    assert_eq!(s.read(ReadInput { path: "/state/notes.md".into(), offset: None, limit: None, line_numbers: false }).unwrap().content, "# remember\n");
    // Forks never write back.
    let f = s.fork().unwrap();
    f.write(WriteInput { path: "/state/fork.txt".into(), content: "x".into(), encoding: None, append: false, create_parents: true }).unwrap();
    drop(f);
    assert!(!std::fs::read_to_string(&file).unwrap().contains("fork.txt"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_drive_is_confined() {
    let dir = std::env::temp_dir().join(format!("jadebox-host-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("inner")).unwrap();
    std::fs::write(dir.join("inner/a.txt"), "host file").unwrap();
    std::fs::write(dir.join("secret.txt"), "secret").unwrap();
    let cfg = json!({"filesystem": {"mounts": [{"path": "/h", "type": "host", "source": dir.join("inner").to_str().unwrap()}]}, "shell": {"commands": ["pack:coreutils"]}});
    let s = sb(cfg);
    assert_eq!(bash(&s, "cat /h/a.txt").stdout, "host file");
    assert_ne!(bash(&s, "cat /h/../secret.txt").stdout, "secret");
    assert!(s.read(ReadInput { path: "/h/../../secret.txt".into(), offset: None, limit: None, line_numbers: false }).is_err());
    bash(&s, "echo new > /h/b.txt");
    assert_eq!(std::fs::read_to_string(dir.join("inner/b.txt")).unwrap(), "new\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn status_reports_everything() {
    let s = sb(json!({"name": "edge-1", "resources": {"cpus": 2, "memory_mb": 16}, "shell": {"commands": ["builtin:echo"], "env": {"MODE": "test"}}}));
    bash(&s, "echo hi; nope");
    let st = s.status();
    assert_eq!(st.name, "edge-1");
    assert_eq!(st.resources.cpus, 2);
    assert_eq!(st.shell.env["MODE"], "test");
    assert_eq!(st.commands.not_found, 1);
    assert_eq!(st.commands.per_command["echo"].calls, 1);
    assert_eq!(st.tools.stats["bash"].calls, 1);
    assert_eq!(st.recent_calls.last().unwrap().summary, "echo hi; nope");
    let v = s.call("status", json!({"recent": false})).unwrap();
    assert!(v["recent_calls"].is_null());
}

#[test]
fn custom_tools() {
    let s = Sandbox::builder(Config::from_json(r#"{"tools": {"custom": {"lookup": {"description": "find a part", "input_schema": {"type": "object"}}}}}"#).unwrap())
        .tool("lookup", |v: serde_json::Value| Ok(json!({"part": v["id"]})))
        .build()
        .unwrap();
    assert_eq!(s.call("lookup", json!({"id": 7})).unwrap()["part"], 7);
    assert!(s.tool_specs().iter().any(|t| t.name == "lookup" && t.description == "find a part"));
    let _ = Arc::new(());
}

#[test]
fn wikipedia_provider_split_flow() {
    let s = sb(json!({"tools": {
        "web_search": {"enabled": true, "max_results": 2, "provider": {"name": "wikipedia", "language": "en"}},
        "web_fetch": {"enabled": true, "max_response_bytes": 40, "provider": {"name": "wikipedia"}}
    }}));
    // Policy is enforced before any network access.
    assert_eq!(s.call("web_fetch", json!({"url": "https://example.com/x"})).unwrap_err().code, "policy_denied");
    // Browser-style split flow with a recorded response.
    let input = s.host_call_prepare("web_search", json!({"query": "jade", "max_results": 9})).unwrap();
    assert_eq!(input["max_results"], 2);
    let req = s.provider_request("web_search", &input).unwrap().unwrap();
    assert!(req.url.contains("srsearch=jade&srlimit=2"));
    let body = r#"{"query":{"search":[{"title":"Jade","snippet":"a <b>gem</b>"},{"title":"Jade Emperor","snippet":""},{"title":"Extra","snippet":""}]}}"#;
    let raw = s.provider_response("web_search", &input, 200, body);
    let out = s.host_call_finish("web_search", &input, raw, 5).unwrap();
    assert_eq!(out["results"].as_array().unwrap().len(), 2);
    assert_eq!(out["results"][0]["url"], "https://en.wikipedia.org/wiki/Jade");
    let input = s.host_call_prepare("web_fetch", json!({"url": "https://en.wikipedia.org/wiki/Jade", "save_to": "/notes/jade.txt"})).unwrap();
    let page = r#"{"query":{"pages":[{"title":"Jade","extract":"Jade is an umbrella term for two different types of decorative rocks.","fullurl":"https://en.wikipedia.org/wiki/Jade"}]}}"#;
    let raw = s.provider_response("web_fetch", &input, 200, page);
    let out = s.host_call_finish("web_fetch", &input, raw, 5).unwrap();
    assert_eq!(out["truncated"], true);
    assert_eq!(s.read(ReadInput { path: "/notes/jade.txt".into(), offset: None, limit: None, line_numbers: false }).unwrap().content.len(), 40);
    let st = s.status();
    assert_eq!(st.tools.stats["web_search"].calls, 1);
    assert_eq!(st.tools.stats["web_fetch"].errors, 1);
}
