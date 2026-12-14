// Startup bundle report and budget (ADR-114).
//
//   node scripts/bundle-report.mjs [distDir] [--base <base>]
//
// Sums what the built index.html loads before the app can draw anything: its
// module script, every modulepreload and every stylesheet. Prints raw and
// gzip sizes, then fails when the gzip total passes the budget in
// scripts/bundle-budget.json. Lazily loaded chunks (the editor, the terminal,
// Shiki's grammars) are not counted: they load when used.
//
// `--base` is the base the build was made with (`vite build --base /app/`;
// default `/`, and `./` for relative URLs). Every URL is resolved against it
// to a file in distDir. The report fails, rather than passing at 0 KB, when
// the entry module script is missing or any URL does not resolve to a built
// file: a total it could not read is not a total under budget.
import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, join, normalize, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

const here = dirname(fileURLToPath(import.meta.url));

const args = process.argv.slice(2);
let base = "/";
const positional = [];
for (let index = 0; index < args.length; index += 1) {
  if (args[index] === "--base") {
    base = args[index + 1] ?? "/";
    index += 1;
  } else if (args[index]?.startsWith("--base=")) {
    base = args[index].slice("--base=".length);
  } else {
    positional.push(args[index]);
  }
}
const dist = positional[0] ?? join(here, "..", "dist");
const budget = JSON.parse(readFileSync(join(here, "bundle-budget.json"), "utf8"));

function fail(message) {
  console.error(message);
  process.exit(1);
}

/** The attributes of every `<tag …>` in `html`, as maps. */
function tags(html, tag) {
  const found = [];
  for (const match of html.matchAll(new RegExp(`<${tag}\\b([^>]*)>`, "gi"))) {
    const attributes = new Map();
    for (const attribute of match[1].matchAll(
      /([^\s=/]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g,
    )) {
      attributes.set(
        attribute[1].toLowerCase(),
        attribute[2] ?? attribute[3] ?? attribute[4] ?? "",
      );
    }
    found.push(attributes);
  }
  return found;
}

// index.html is served at the base, so its URLs resolve against it. A
// relative base (`./`, ``) serves from wherever the page is: the dist root.
const page = new URL(base.startsWith("/") ? base : "/", "https://build.invalid");
const basePath = page.pathname.endsWith("/") ? page.pathname : `${page.pathname}/`;

/** The built file a URL in index.html names, relative to dist, or an error. */
function resolveAsset(url) {
  const resolved = new URL(url, page);
  if (resolved.origin !== page.origin) return { error: `${url} is not part of this build` };
  const pathname = decodeURIComponent(resolved.pathname);
  if (!pathname.startsWith(basePath)) {
    return { error: `${url} is outside the base ${basePath} (pass the build's --base)` };
  }
  const relative = normalize(pathname.slice(basePath.length));
  if (relative.startsWith(`..${sep}`) || relative === "..") return { error: `${url} leaves dist` };
  const file = join(dist, relative);
  if (!existsSync(file) || !statSync(file).isFile()) {
    return { error: `${url} resolves to ${relative}, which is not in ${dist} (wrong --base?)` };
  }
  return { file, relative };
}

const html = readFileSync(join(dist, "index.html"), "utf8");
const entries = tags(html, "script")
  .filter((attributes) => attributes.get("type") === "module" && attributes.get("src"))
  .map((attributes) => attributes.get("src"));
if (entries.length === 0) fail("index.html has no module script: nothing to measure.");

const urls = new Set(entries);
for (const attributes of tags(html, "link")) {
  const rel = (attributes.get("rel") ?? "").toLowerCase().split(/\s+/);
  const href = attributes.get("href");
  if (href && (rel.includes("modulepreload") || rel.includes("stylesheet"))) urls.add(href);
}

const rows = [];
const errors = [];
for (const url of urls) {
  const asset = resolveAsset(url);
  if (asset.error) {
    errors.push(asset.error);
    continue;
  }
  const bytes = readFileSync(asset.file);
  rows.push({
    url,
    path: asset.relative,
    raw: bytes.length,
    gzip: gzipSync(bytes).length,
    text: asset.relative.endsWith(".js") ? bytes.toString("utf8") : "",
  });
}
if (errors.length > 0) {
  fail(`Could not measure the startup bundle:\n  ${errors.join("\n  ")}`);
}
for (const entry of entries) {
  if (!rows.some((row) => row.url === entry)) fail(`The entry script ${entry} was not measured.`);
}
rows.sort((left, right) => right.gzip - left.gzip);

const kb = (bytes) => `${(bytes / 1024).toFixed(1)} KB`;
const total = rows.reduce((sum, row) => ({ raw: sum.raw + row.raw, gzip: sum.gzip + row.gzip }), {
  raw: 0,
  gzip: 0,
});
for (const row of rows) {
  console.log(`${kb(row.raw).padStart(11)}  ${kb(row.gzip).padStart(10)} gz  ${row.path}`);
}
console.log(`${kb(total.raw).padStart(11)}  ${kb(total.gzip).padStart(10)} gz  startup total`);

const limit = budget.startupGzipBytes;
if (total.gzip > limit) {
  fail(
    `Startup bundle is ${kb(total.gzip)} gzip, over its budget of ${kb(limit)}. ` +
      "Load the new code lazily, or raise scripts/bundle-budget.json in the same change and say why.",
  );
}

const forbidden = Array.isArray(budget.forbiddenInStartup) ? budget.forbiddenInStartup : [];
const leaks = [];
for (const rule of forbidden) {
  for (const row of rows) {
    if (row.text && row.text.includes(rule.pattern)) {
      leaks.push(`${rule.id} found in ${row.path} (${rule.reason})`);
    }
  }
}
if (leaks.length > 0) {
  fail(
    "Heavy or lazy-only modules leaked into the startup bundle:\n" +
      `  ${leaks.join("\n  ")}\n` +
      "Move the import behind a lazy boundary in lazyPanes.tsx or lazyDialogs.tsx (docs/performance.md).",
  );
}
console.log(`Within the startup budget of ${kb(limit)} gzip.`);
