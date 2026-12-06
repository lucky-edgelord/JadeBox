import { test } from "node:test";
import assert from "node:assert/strict";
import { writeFileSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { JadeBox, ToolError } from "./jadebox.mjs";

const binary = process.env.JADEBOX_BIN ?? "jadebox";

test("tools, host callbacks and forks", async () => {
  const dir = mkdtempSync(join(tmpdir(), "jb-"));
  const config = join(dir, "cfg.json");
  writeFileSync(config, JSON.stringify({
    tools: { web_search: { enabled: true } },
    shell: { commands: ["pack:coreutils", "host:hello"] },
  }));
  const jb = new JadeBox({
    config, binary,
    tools: { web_search: async ({ query }) => ({ results: [{ title: query, url: "https://x", snippet: "" }] }) },
    commands: { hello: ({ argv, stdin }) => `hello ${argv.slice(1).join(" ")} ${stdin.trim()}\n` },
  });
  assert.equal((await jb.bash("echo js | hello world")).stdout, "hello world js\n");
  assert.equal((await jb.call("web_search", { query: "q" })).results[0].title, "q");
  await assert.rejects(jb.edit("/missing", "a", "b"), (e) => e instanceof ToolError && e.code === "not_found");
  const f = await jb.fork();
  await jb.call("write", { path: "/only-fork", content: "x" }, f);
  assert.equal((await jb.execute("read", { path: "/only-fork" })).ok, false);
  assert.equal((await jb.call("read", { path: "/only-fork" }, f)).content, "x");
  const names = (await jb.toolSpecs()).map((t) => t.name);
  assert.deepEqual(names, ["bash", "read", "write", "edit", "delete", "status", "web_search"]);
  await jb.shutdown();
});
