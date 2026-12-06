import json
import threading

import pytest

import jadebox


def make(**extra):
    cfg = {"shell": {"commands": ["pack:coreutils", "pack:text"], "cwd": "/work"}}
    cfg.update(extra)
    return jadebox.Sandbox(cfg)


def test_empty_shell_and_basic_tools():
    sb = jadebox.Sandbox({})
    assert sb.bash("ls")["exit_code"] == 127
    sb = make()
    assert sb.bash("echo hi | tr a-z A-Z")["stdout"] == "HI\n"
    sb.write("notes/a.md", "alpha\nbeta\n")
    assert sb.read("notes/a.md", offset=2)["content"] == "beta\n"
    assert sb.read_text("/work/notes/a.md") == "alpha\nbeta\n"
    out = sb.edit("notes/a.md", "beta", "gamma")
    assert "+gamma" in out["diff"]
    with pytest.raises(jadebox.ToolError) as e:
        sb.edit("notes/a.md", "zzz", "y")
    assert e.value.args[0] == "no_match"
    assert sb.execute("delete", {"path": "/"})["error"]["code"] == "permission_denied"
    assert sb.delete("notes", recursive=True)["deleted"]


def test_tool_specs_shapes():
    sb = make(tools={"delete": False})
    names = [t["name"] for t in sb.tool_specs()]
    assert names == ["bash", "read", "write", "edit", "status"]
    assert jadebox.anthropic_tools(sb)[0]["input_schema"]["type"] == "object"
    assert jadebox.openai_tools(sb)[0]["function"]["name"] == "bash"


def test_python_tool_handlers_and_policy():
    seen = []

    def search(inp):
        seen.append(inp["query"])
        return {"results": [{"title": "t", "url": "https://example.com", "snippet": "s"}]}

    sb = jadebox.Sandbox(
        {"tools": {"web_search": {"enabled": True}, "http_request": {"enabled": True, "allowed_domains": ["api.local"]}}},
        tools={"web_search": search},
    )
    assert sb.call("web_search", {"query": "jade"})["results"][0]["title"] == "t"
    assert seen == ["jade"]
    r = sb.execute("http_request", {"url": "https://other.com"})
    assert r["error"]["code"] == "policy_denied"
    assert sb.execute("http_request", {"url": "https://api.local/x"})["error"]["code"] == "not_implemented"
    sb.set_tool("http_request", lambda i: {"status": 200, "body": "pong"})
    assert sb.call("http_request", {"url": "https://api.local/x"})["body"] == "pong"


def test_python_commands():
    def shout(ctx):
        """Upper-case stdin."""
        ctx.write(ctx.stdin.upper())
        return 0

    def count(ctx):
        return str(len(ctx.list_dir(ctx.args[0]))) + "\n"

    sb = jadebox.Sandbox({"shell": {"commands": ["builtin:echo", "host:shout"]}}, commands={"shout": shout})
    assert sb.bash("echo quiet | shout")["stdout"] == "QUIET\n"
    sb.add_command("count", count, summary="count entries", fs_read=["/data"])
    sb.write("/data/a", "1")
    sb.write("/data/b", "2")
    assert sb.bash("count /data")["stdout"] == "2\n"
    r = sb.bash("count /etc")
    assert r["exit_code"] == 1 and "permission denied" in r["stderr"]

    def boom(ctx):
        raise RuntimeError("bad sensor")

    sb.add_command("boom", boom)
    r = sb.bash("boom")
    assert r["exit_code"] == 1 and "bad sensor" in r["stderr"]
    names = [c["name"] for c in sb.status()["shell"]["commands"]]
    assert names == ["boom", "count", "echo", "shout"]


def test_training_primitives():
    sb = make(determinism={"clock_ms": 1_000_000, "random_seed": 1})
    sb.bash("echo v1 > state; X=1")
    snap = sb.snapshot()
    child = sb.fork()
    child.bash("echo v2 > state")
    assert sb.read_text("state") == "v1\n"
    assert child.read_text("state") == "v2\n"
    sb.bash("rm state")
    sb.restore(snap)
    assert sb.bash("cat state; echo $X")["stdout"] == "v1\n1\n"
    sb.reset()
    assert sb.bash("ls state")["exit_code"] != 0
    again = jadebox.Sandbox.from_snapshot(snap)
    assert again.read_text("/work/state") == "v1\n"
    a, b = make(determinism={"random_seed": 9, "clock_ms": 5}), make(determinism={"random_seed": 9, "clock_ms": 5})
    assert a.bash("echo $RANDOM; date +%s")["stdout"] == b.bash("echo $RANDOM; date +%s")["stdout"]


def test_parallel_sandboxes_release_the_gil():
    base = make(resources={"cpus": 2})
    results = {}

    def worker(i):
        sb = base.fork()
        out = sb.bash(f"for n in $(seq 1 2000); do :; done; echo {i}")
        results[i] = out["stdout"]

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert results == {i: f"{i}\n" for i in range(8)}


def test_cancel_from_another_thread():
    sb = make()
    timer = threading.Timer(0.2, sb.cancel)
    timer.start()
    out = sb.bash("while true; do :; done")
    assert out["exit_code"] == 130
    assert sb.bash("echo alive")["stdout"] == "alive\n"


def test_config_helpers():
    schema = jadebox.config_schema()
    assert "resources" in schema["properties"]
    with pytest.raises(jadebox.JadeBoxError):
        jadebox.validate_config({"tools": {"nope": True}})
    cfg = jadebox.validate_config(json.dumps({"name": "x"}))
    assert cfg["name"] == "x"
    mods = jadebox.builtin_commands()
    assert "grep" in mods["modules"] and "coreutils" in mods["packs"]
    st = make(resources={"memory_mb": 8}).status()
    assert st["resources"]["memory"]["limit"] == 8 * 1024 * 1024


def test_wikipedia_provider_config_and_policy():
    sb = jadebox.Sandbox({"tools": {
        "web_search": {"enabled": True, "provider": {"name": "wikipedia", "language": "en", "user_agent": "Test/1.0 (test@example.com)"}},
        "web_fetch": {"enabled": True, "provider": {"name": "wikipedia"}},
    }})
    assert sb.status()["tools"]["missing_handlers"] == []
    assert sb.execute("web_fetch", {"url": "https://example.com/"})["error"]["code"] == "policy_denied"
    # A host implementation always wins over the provider.
    sb.set_tool("web_search", lambda i: {"results": [{"title": "stub", "url": "https://en.wikipedia.org/wiki/Stub", "snippet": ""}]})
    assert sb.call("web_search", {"query": "x"})["results"][0]["title"] == "stub"
