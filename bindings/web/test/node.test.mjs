import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { Sandbox, ToolError, init, validateConfig, builtinCommands, configSchema } from "../dist/jadebox.js";

await init(readFileSync(new URL("../dist/jadebox_web_bg.wasm", import.meta.url)));

const searchBody = JSON.stringify({ query: { search: [
  { title: "Jade", snippet: "<span class=\"searchmatch\">Jade</span> is a gem &amp; rock" },
  { title: "Jade Emperor", snippet: "deity" },
] } });
const pageBody = JSON.stringify({ query: { pages: [{ title: "Jade", extract: "Jade is an umbrella term for two minerals.", fullurl: "https://en.wikipedia.org/wiki/Jade" }] } });

test("shell, files and edit", async () => {
  const sb = await Sandbox.create({ shell: { cwd: "/work", commands: ["pack:coreutils", "pack:text"] } });
  assert.equal((await sb.bash("echo hi | tr a-z A-Z")).stdout, "HI\n");
  await sb.write("src/a.txt", "one\ntwo\n");
  const e = await sb.edit("src/a.txt", "two", "TWO");
  assert.match(e.diff, /\+TWO/);
  assert.equal(await sb.readText("/work/src/a.txt"), "one\nTWO\n");
  await assert.rejects(sb.edit("src/a.txt", "zzz", "y"), (err) => err instanceof ToolError && err.code === "no_match");
  const r = await sb.bash("date +%Y | wc -c; ls -l src | wc -l");
  assert.equal(r.exit_code, 0);
  assert.equal(r.stdout.split("\n")[0], "5");
});

test("empty shell by default", async () => {
  const sb = await Sandbox.create({});
  assert.equal((await sb.bash("ls")).exit_code, 127);
  assert.deepEqual(sb.toolSpecs().map((t) => t.name), ["bash", "read", "write", "edit", "delete", "status"]);
  assert.equal(sb.openaiTools()[0].type, "function");
});

test("JavaScript commands with filesystem access", async () => {
  const sb = await Sandbox.create({ shell: { commands: ["builtin:echo"] } }, {
    commands: {
      shout: (ctx) => ctx.stdin.toUpperCase(),
      count: { run: (ctx) => `${ctx.listDir(ctx.args[0]).length}\n`, summary: "count entries" },
      save: (ctx) => { ctx.writeFile("/out.txt", ctx.args.join(" ")); return 0; },
      boom: () => { throw new Error("sensor offline"); },
    },
  });
  assert.equal((await sb.bash("echo quiet | shout")).stdout, "QUIET\n");
  await sb.write("/d/a", "1"); await sb.write("/d/b", "2");
  assert.equal((await sb.bash("count /d")).stdout, "2\n");
  await sb.bash("save hello world");
  assert.equal(await sb.readText("/out.txt"), "hello world");
  const r = await sb.bash("boom");
  assert.equal(r.exit_code, 1);
  assert.match(r.stderr, /sensor offline/);
  assert.equal(sb.status().shell.commands.find((c) => c.name === "count").summary, "count entries");
});

test("wikipedia provider via fetch (mocked) and policy", async () => {
  const seen = [];
  const httpGet = async (req) => {
    seen.push(req);
    return { status: 200, body: req.url.includes("list=search") ? searchBody : pageBody };
  };
  const sb = await Sandbox.create({ tools: {
    web_search: { enabled: true, max_results: 5, provider: { name: "wikipedia", language: "en", user_agent: "Test/1.0 (test@example.com)" } },
    web_fetch: { enabled: true, provider: { name: "wikipedia" } },
  } }, { httpGet });
  const s = await sb.webSearch("jade");
  assert.equal(s.results[0].snippet, "Jade is a gem & rock");
  assert.equal(s.results[0].url, "https://en.wikipedia.org/wiki/Jade");
  assert.equal(seen[0].user_agent, "Test/1.0 (test@example.com)");
  assert.match(seen[0].url, /^https:\/\/en\.wikipedia\.org\/w\/api\.php\?action=query&list=search&srsearch=jade&srlimit=5/);
  const page = await sb.webFetch(s.results[0].url, { save_to: "/notes/jade.txt" });
  assert.equal(page.status, 200);
  assert.match(await sb.readText("/notes/jade.txt"), /^Jade\n\nJade is an umbrella term/);
  const denied = await sb.execute("web_fetch", { url: "https://example.com/" });
  assert.equal(denied.error.code, "policy_denied");
  const limited = await Sandbox.create({ tools: { web_search: { enabled: true, provider: { name: "wikipedia" } } } },
    { httpGet: async () => ({ status: 429, body: "too many" }) });
  assert.equal((await limited.execute("web_search", { query: "x" })).error.code, "rate_limited");
  assert.equal(sb.status().tools.stats.web_search.calls, 1);
});

test("custom async tools and missing implementations", async () => {
  const sb = await Sandbox.create({ tools: { http_request: { enabled: true, allowed_domains: ["api.local"] }, custom: { lookup: { description: "find a part" } } } }, {
    tools: { lookup: async ({ id }) => ({ part: id * 2 }) },
  });
  assert.deepEqual(await sb.call("lookup", { id: 21 }), { part: 42 });
  assert.equal((await sb.execute("http_request", { url: "https://api.local/x" })).error.code, "not_implemented");
  assert.equal((await sb.execute("http_request", { url: "https://evil.com" })).error.code, "policy_denied");
  sb.setTool("http_request", async () => ({ status: 200, body: "pong" }));
  assert.equal((await sb.call("http_request", { url: "https://api.local/x" })).body, "pong");
});

test("fork, snapshot, reset, determinism", async () => {
  const cfg = { determinism: { clock_ms: 1000, random_seed: 7 }, shell: { commands: ["pack:coreutils"] } };
  const sb = await Sandbox.create(cfg);
  await sb.bash("echo base > f; X=1");
  const child = sb.fork();
  await child.bash("echo changed > f");
  assert.equal(await sb.readText("/f"), "base\n");
  assert.equal(await child.readText("/f"), "changed\n");
  const snap = sb.snapshot();
  sb.reset();
  assert.equal((await sb.execute("read", { path: "/f" })).ok, false);
  sb.restore(snap);
  assert.equal((await sb.bash("cat f; echo $X")).stdout, "base\n1\n");
  const again = await Sandbox.fromSnapshot(snap);
  assert.equal(await again.readText("/f"), "base\n");
  const a = await Sandbox.create(cfg), b = await Sandbox.create(cfg);
  const cmd = "echo $RANDOM; date +%s";
  assert.equal((await a.bash(cmd)).stdout, (await b.bash(cmd)).stdout);
});

test("helpers", async () => {
  assert.equal((await validateConfig({ name: "x" })).name, "x");
  await assert.rejects(validateConfig({ tools: { nope: true } }), /unknown field/);
  assert.ok((await builtinCommands()).modules.grep);
  assert.ok((await configSchema()).properties.resources);
});

test("config host: commands are supplied by JS at construction", async () => {
  const sb = await Sandbox.create(
    { shell: { commands: [{ name: "temp", source: "host:sensor", fs_read: ["/sensors"], summary: "read temperature" }] } },
    { commands: { sensor: (ctx) => (ctx.exists("/etc/x") ? "leak\n" : "21.5\n"), extra: () => "extra\n" } },
  );
  assert.equal((await sb.bash("temp")).stdout, "21.5\n");
  assert.equal((await sb.bash("extra")).stdout, "extra\n");
  const names = sb.status().shell.commands.map((c) => [c.name, c.summary]);
  assert.deepEqual(names, [["extra", ""], ["temp", "read temperature"]]);
  await assert.rejects(Sandbox.create({ shell: { commands: ["host:missing"] } }), /did not provide it/);
  const f = sb.fork();
  assert.equal((await f.bash("temp; extra")).stdout, "21.5\nextra\n");
});
