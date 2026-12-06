# jadebox-web

JadeBox compiled to WebAssembly: a sandboxed shell, virtual filesystem and agent tool API that runs entirely in the browser (and in Deno, Bun and Node).

```html
<script type="module">
  import { Sandbox } from "https://cdn.jsdelivr.net/npm/jadebox-web@0.1.0/dist/jadebox.js";
  const sb = await Sandbox.create({ shell: { commands: ["pack:coreutils"] } });
  console.log((await sb.bash("echo hello | tr a-z A-Z")).stdout);
</script>
```

See **[USAGE.md](USAGE.md)** for CDN URLs, configuration, the Wikipedia provider, JavaScript commands, agent loops and limitations. Build from source with `./build.sh`.
