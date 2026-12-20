// Build the embedded web UI artifacts consumed by the Rust daemon via
// `include_str!`:
//
//   webui/src/{main,login}.ts + templates/*.html + src/*.css
//     -> crates/tsshd/assets/webui.html        (GET /)
//     -> crates/tsshd/assets/webui_login.html  (401 token form)
//
// Usage (from webui/):  bun run build            # regenerate both artifacts
//                       bun scripts/build.ts --check   # fail if out of date
//                       bun scripts/build.ts --minify  # NOT for committed assets
//
// Bun is a development/packaging-time tool only: the generated HTML is fully
// self-contained and the daemon never invokes bun at runtime.
//
// The inline JS is deliberately left unminified: minification renames
// identifiers (e.g. `setInterval(fetchStatus, 5000)`), and the Rust asset
// tests in crates/tsshd/src/api.rs assert on the readable names. `--minify`
// exists for size experiments only and its output should not be committed.

import { build } from "bun";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";

const WEBUI_DIR = join(import.meta.dir, "..");
const SRC_DIR = join(WEBUI_DIR, "src");
const TEMPLATE_DIR = join(WEBUI_DIR, "templates");
const OUT_DIR = join(WEBUI_DIR, "..", "crates", "tsshd", "assets");

const SCRIPT_PLACEHOLDER = "/*__WEBUI_SCRIPT__*/";
const STYLE_PLACEHOLDER = "/*__WEBUI_STYLE__*/";

// `write: false` is supported by the Bun runtime but missing from the
// @types/bun BuildConfig declaration at this version, so widen the type.
type BunBuildConfig = Parameters<typeof build>[0] & { write?: boolean };

async function bundleScript(entry: string, minify: boolean): Promise<string> {
  const config: BunBuildConfig = {
    entrypoints: [join(SRC_DIR, entry)],
    target: "browser",
    format: "iife",
    minify,
    write: false,
    // No sourcemap comment: the daemon embeds the script inline and must not
    // reference external files.
    sourcemap: "none",
  };
  const result = await build(config);
  if (!result.success || result.outputs.length !== 1) {
    const messages = result.logs.map((log) => String(log)).join("\n");
    throw new Error("bun build failed for " + entry + "\n" + messages);
  }
  const code = (await result.outputs[0].text()).trim();
  if (code.includes("</script")) {
    // An inline script cannot contain a literal closing tag.
    throw new Error(entry + " bundle contains `</script`; refusing to inline");
  }
  return code;
}

async function assemble(
  entry: string,
  template: string,
  css: string,
  minify: boolean,
): Promise<string> {
  const [markup, style, script] = await Promise.all([
    readFile(join(TEMPLATE_DIR, template), "utf8"),
    readFile(join(SRC_DIR, css), "utf8"),
    bundleScript(entry, minify),
  ]);
  for (const placeholder of [SCRIPT_PLACEHOLDER, STYLE_PLACEHOLDER]) {
    if (!markup.includes(placeholder)) {
      throw new Error(template + " is missing placeholder " + placeholder);
    }
  }
  const html = markup
    .replace(STYLE_PLACEHOLDER, () => style.trim())
    .replace(SCRIPT_PLACEHOLDER, () => script);
  return html.endsWith("\n") ? html : html + "\n";
}

async function main(): Promise<void> {
  const args = new Set(process.argv.slice(2));
  const check = args.has("--check");
  const minify = args.has("--minify");
  const unknown = [...args].filter((arg) => arg !== "--check" && arg !== "--minify");
  if (unknown.length > 0) {
    console.error("unknown argument(s): " + unknown.join(", "));
    console.error("usage: bun scripts/build.ts [--check] [--minify]");
    process.exit(2);
  }

  const targets: Array<{ entry: string; template: string; css: string; out: string }> = [
    { entry: "main.ts", template: "status.html", css: "status.css", out: "webui.html" },
    { entry: "login.ts", template: "login.html", css: "login.css", out: "webui_login.html" },
  ];

  let stale = 0;
  for (const target of targets) {
    const html = await assemble(target.entry, target.template, target.css, minify);
    const outPath = join(OUT_DIR, target.out);
    if (check) {
      const current = await readFile(outPath, "utf8").catch(() => "");
      if (current !== html) {
        stale += 1;
        console.error("out of date: " + outPath);
      } else {
        console.log("up to date:  " + outPath + " (" + Buffer.byteLength(html) + " bytes)");
      }
    } else {
      await writeFile(outPath, html);
      console.log(
        "wrote " +
          outPath +
          " (" +
          Buffer.byteLength(html) +
          " bytes, inline JS " +
          (minify ? "minified" : "unminified") +
          ")",
      );
    }
  }
  if (check && stale > 0) {
    console.error(stale + " artifact(s) out of date; run `bun run build` in webui/");
    process.exit(1);
  }
}

await main();
