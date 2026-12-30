// Startup bundle report and budget (ADR-114).
//
//   node scripts/bundle-report.mjs [distDir] [--base <base>] [--src-root <dir>]
//
// Sums what the built index.html loads before the app can draw anything: its
// module script, every modulepreload and every stylesheet. Prints raw and
// gzip sizes, then fails when the gzip total passes the budget in
// scripts/bundle-budget.json. Lazily loaded chunks (the editor, the terminal,
// Shiki's grammars) are not counted: they load when used.
//
// Also reads `<distDir>/.vite/bundle-modules.json` (emitted by Vite during
// `build`) to verify the exact module IDs in the static startup graph:
//   1. No forbidden heavy module or non-startup locale JSON leaked into startup.
//   2. No startup `src/` module calls `i18n.t("<non-startup ns>:…")` or
//      `useTranslation("<non-startup ns>")`.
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
let srcRoot = join(here, "..");
const positional = [];
for (let index = 0; index < args.length; index += 1) {
  if (args[index] === "--base") {
    base = args[index + 1] ?? "/";
    index += 1;
  } else if (args[index]?.startsWith("--base=")) {
    base = args[index].slice("--base=".length);
  } else if (args[index] === "--src-root") {
    srcRoot = args[index + 1] ?? srcRoot;
    index += 1;
  } else if (args[index]?.startsWith("--src-root=")) {
    srcRoot = args[index].slice("--src-root=".length);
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
    path: asset.relative.replace(/\\/g, "/"),
    raw: bytes.length,
    gzip: gzipSync(bytes).length,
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

// Verify the emitted static startup module graph against forbidden modules
// and non-startup i18n namespace usage.
const metaFile = join(dist, ".vite", "bundle-modules.json");
const forbidden = Array.isArray(budget.forbiddenInStartup) ? budget.forbiddenInStartup : [];
if (!existsSync(metaFile)) {
  fail(
    `Missing ${metaFile}: rebuild with Vite so the static startup module graph can be verified.`,
  );
}
const meta = JSON.parse(readFileSync(metaFile, "utf8"));
const chunks = meta?.chunks ?? {};

// Walk only static imports starting from every JS asset loaded by index.html.
const visitedChunks = new Set();
const stack = rows.filter((row) => row.path.endsWith(".js")).map((row) => row.path);
while (stack.length > 0) {
  const chunkFile = stack.pop();
  if (!chunkFile || visitedChunks.has(chunkFile)) continue;
  visitedChunks.add(chunkFile);
  const info = chunks[chunkFile];
  if (!info) continue;
  for (const imported of info.imports ?? []) {
    if (!visitedChunks.has(imported)) stack.push(imported);
  }
}

/** Map from normalized emitted module ID -> startup chunk filename. */
const startupModules = new Map();
for (const chunkFile of visitedChunks) {
  const info = chunks[chunkFile];
  for (const moduleId of info?.modules ?? []) {
    if (!startupModules.has(moduleId)) startupModules.set(moduleId, chunkFile);
  }
}

const leaks = [];
for (const rule of forbidden) {
  const patterns = Array.isArray(rule.modules) ? rule.modules : rule.module ? [rule.module] : [];
  for (const [moduleId, chunkFile] of startupModules) {
    if (patterns.some((pattern) => moduleId.includes(pattern))) {
      leaks.push(`${rule.id} (${moduleId}) in ${chunkFile} — ${rule.reason}`);
      break;
    }
  }
}
if (leaks.length > 0) {
  fail(
    "Heavy or lazy-only modules leaked into the static startup graph:\n" +
      `  ${leaks.join("\n  ")}\n` +
      "Move the import behind a lazy boundary in lazyPanes.tsx or lazyDialogs.tsx (docs/performance.md).",
  );
}

// Guard against startup and boot-watcher source files reading lazy i18n
// namespaces synchronously via imperative `t("<ns>:…")` (including ternaries)
// or eagerly via `useTranslation("<ns>")`.
const startupNamespaces = new Set(
  Array.isArray(budget.startupNamespaces)
    ? budget.startupNamespaces
    : ["common", "shell", "sidebar", "threadShell"],
);
const lazyNamespaces = new Set(
  Array.isArray(budget.lazyNamespaces)
    ? budget.lazyNamespaces
    : [
        "settings",
        "dialogs",
        "library",
        "usage",
        "pairing",
        "memory",
        "ide",
        "pullRequests",
        "commands",
        "composer",
        "welcome",
        "issues",
        "preview",
        "devices",
        "thread",
      ],
);
const bootModules = new Map(startupModules);
const bootStack = Object.entries(chunks)
  .filter(([, info]) => (info?.modules ?? []).includes("src/bootWatchers.ts"))
  .map(([chunkFile]) => chunkFile);
const visitedBootChunks = new Set(visitedChunks);
while (bootStack.length > 0) {
  const chunkFile = bootStack.pop();
  if (!chunkFile || visitedBootChunks.has(chunkFile)) continue;
  visitedBootChunks.add(chunkFile);
  const info = chunks[chunkFile];
  for (const moduleId of info?.modules ?? []) {
    if (!bootModules.has(moduleId)) bootModules.set(moduleId, chunkFile);
  }
  for (const imported of info?.imports ?? []) {
    if (!visitedBootChunks.has(imported)) bootStack.push(imported);
  }
}

/**
 * Every lazy namespace `source` reads, by form:
 *   - `imperative`: `t("<ns>:key")` / `i18n.t("<ns>:key")` (any `"<ns>:key"`
 *     string), `t("key", { ns: "<ns>" })` and `getFixedT(lng, "<ns>")`;
 *   - `hook`: `useTranslation("<ns>")` / `useTranslation([..., "<ns>"])`.
 * Returns `{ ns, form, text }` per reference.
 */
function namespaceRefs(source) {
  const refs = [];
  const names = [...lazyNamespaces].join("|");
  for (const match of source.matchAll(
    new RegExp(`["'\`](${names}):([a-zA-Z0-9_.$\`{}-]+)["'\`]`, "g"),
  )) {
    // `thread:${id}` names a thread (a memory scope, an alert, a reference), not a text.
    if (match[1] === "thread" && match[2].startsWith("${")) continue;
    refs.push({ ns: match[1], form: "imperative", text: `"${match[1]}:${match[2]}"` });
  }
  for (const match of source.matchAll(new RegExp(`\\bns:\\s*["'\`](${names})["'\`]`, "g"))) {
    refs.push({ ns: match[1], form: "imperative", text: `{ ns: "${match[1]}" }` });
  }
  for (const match of source.matchAll(
    /\bgetFixedT\(\s*[^,()]*,\s*(\[[^\]]*\]|["'`][a-zA-Z]+["'`])/g,
  )) {
    for (const nsMatch of match[1].matchAll(/["'`]([a-zA-Z]+)["'`]/g)) {
      if (lazyNamespaces.has(nsMatch[1])) {
        refs.push({ ns: nsMatch[1], form: "imperative", text: `getFixedT(…, "${nsMatch[1]}")` });
      }
    }
  }
  for (const match of source.matchAll(/\buseTranslation\(\s*(\[[^\]]+\]|["'`][a-zA-Z]+["'`])/g)) {
    for (const nsMatch of match[1].matchAll(/["'`]([a-zA-Z]+)["'`]/g)) {
      if (lazyNamespaces.has(nsMatch[1])) {
        refs.push({ ns: nsMatch[1], form: "hook", text: `useTranslation("${nsMatch[1]}")` });
      }
    }
  }
  return refs;
}

/** The source of a built `src/` script module, or null (CSS, JSON, virtual). */
function sourceOf(moduleId) {
  if (!moduleId.startsWith("src/") || moduleId === "src/lib/i18n/index.ts") return null;
  if (!/\.(ts|tsx|js|jsx)$/.test(moduleId)) return null;
  const fullPath = join(srcRoot, moduleId);
  return existsSync(fullPath) ? readFileSync(fullPath, "utf8") : null;
}

// Locale catalogues: only the startup namespaces' English files may be in the
// static startup graph. Every other catalogue, and every non-English one,
// loads lazily (`ensureNamespaces`, `loadLocale`) even if nothing calls `t()`
// on it yet.
const localeLeaks = [];
for (const [moduleId, chunkFile] of startupModules) {
  const locale = /src\/lib\/i18n\/locales\/([^/]+)\/([^/]+)\.json$/.exec(moduleId);
  if (!locale) continue;
  const [, language, ns] = locale;
  if (language !== "en" || !startupNamespaces.has(ns)) {
    localeLeaks.push(`${moduleId} in ${chunkFile}`);
  }
}
if (localeLeaks.length > 0) {
  fail(
    "Locale catalogues outside the startup set (en/common, en/shell, en/sidebar, en/threadShell) are in the static startup graph:\n" +
      `  ${localeLeaks.join("\n  ")}\n` +
      "Load them with their screen's namespaces (lazyPanes.tsx / lazyDialogs.tsx) instead of importing them.",
  );
}

const i18nViolations = [];
for (const [moduleId, chunkFile] of bootModules) {
  const source = sourceOf(moduleId);
  if (source === null) continue;
  for (const ref of namespaceRefs(source)) {
    if (startupNamespaces.has(ref.ns)) continue;
    if (ref.form === "hook" && !startupModules.has(moduleId)) continue;
    i18nViolations.push(
      `${moduleId} (in ${chunkFile}) reads ${ref.text} — "${ref.ns}" is not a startup namespace`,
    );
  }
}
if (i18nViolations.length > 0) {
  fail(
    "Startup modules reference non-startup i18n namespaces (causes raw keys or eager catalogue fetches at boot):\n" +
      `  ${i18nViolations.join("\n  ")}\n` +
      "Move boot/shell keys into a startup namespace (common, shell, sidebar, threadShell) or use translateNamespace() in async paths.",
  );
}

// Each lazy screen awaits the namespaces its loader declares
// (`PANE_NAMESPACES` in lazyPanes.tsx, `DIALOG_NAMESPACES` in lazyDialogs.tsx)
// before it first renders. Every lazy namespace read anywhere in the screen's
// static graph must be in that list, or its first render shows raw keys (a
// hook re-renders once the catalogue arrives; an imperative `t()` never does).
// `lazyNamespaceAllowlist` in bundle-budget.json names the few reads that sit
// in a shared chunk but never run on that screen.
const loaderFiles = [
  ["src/components/shell/lazyPanes.tsx", "PANE_NAMESPACES"],
  ["src/components/shell/lazyDialogs.tsx", "DIALOG_NAMESPACES"],
];

/** `{ name, module, namespaces }` for each `lazyPane(...)` loader in `file`. */
function readLoaders(file, constant) {
  const source = readFileSync(join(srcRoot, file), "utf8");
  const table = new RegExp(`export const ${constant} = \\{([\\s\\S]*?)\\n\\}`).exec(source);
  if (!table) fail(`${file} has no \`export const ${constant} = { … }\` table.`);
  const declared = new Map();
  for (const entry of table[1].matchAll(/(\w+):\s*\[([^\]]*)\]/g)) {
    declared.set(
      entry[1],
      [...entry[2].matchAll(/["']([a-zA-Z]+)["']/g)].map((m) => m[1]),
    );
  }
  const loaders = [];
  const calls = [...source.matchAll(/const (\w+) = lazyPane\b/g)];
  for (const [index, call] of calls.entries()) {
    const body = source.slice(call.index, calls[index + 1]?.index ?? source.length);
    const target = /import\(\s*["']@\/([^"']+)["']\s*\)/.exec(body);
    if (!target) continue;
    const key = new RegExp(`${constant}\\.(\\w+)`).exec(body)?.[1];
    if (!key || !declared.has(key)) {
      fail(`${file}: loader \`${call[1]}\` must take its namespaces from ${constant}.`);
    }
    const module = [".tsx", ".ts", "/index.tsx", "/index.ts"]
      .map((extension) => `src/${target[1]}${extension}`)
      .find((candidate) => existsSync(join(srcRoot, candidate)));
    if (!module)
      fail(`${file}: loader \`${call[1]}\` imports @/${target[1]}, which does not exist.`);
    loaders.push({ name: key, module, namespaces: new Set(declared.get(key)) });
  }
  if (loaders.length === 0) fail(`${file}: found no lazyPane loaders to check.`);
  return loaders;
}

const allowlist = Array.isArray(budget.lazyNamespaceAllowlist) ? budget.lazyNamespaceAllowlist : [];
const graph = meta?.graph;
const loaderViolations = [];
const builtModules = new Set(Object.values(chunks).flatMap((info) => info?.modules ?? []));
for (const [file, constant] of loaderFiles) {
  // Only the loaders this build contains (fixtures and other apps have none).
  if (!builtModules.has(file) || !existsSync(join(srcRoot, file))) continue;
  if (!graph) fail(`${metaFile} has no module graph: rebuild with Vite.`);
  for (const loader of readLoaders(file, constant)) {
    if (!graph[loader.module]) {
      loaderViolations.push(`${loader.name}: ${loader.module} is not in the build`);
      continue;
    }
    // The screen's own static graph. Startup modules are checked above and
    // may only read startup namespaces, so the walk stops at them.
    const seen = new Set();
    const queue = [loader.module];
    while (queue.length > 0) {
      const moduleId = queue.pop();
      if (!moduleId || seen.has(moduleId) || startupModules.has(moduleId)) continue;
      seen.add(moduleId);
      for (const imported of graph[moduleId] ?? []) queue.push(imported);
    }
    const reported = new Set();
    for (const moduleId of seen) {
      const source = sourceOf(moduleId);
      if (source === null) continue;
      for (const ref of namespaceRefs(source)) {
        if (loader.namespaces.has(ref.ns)) continue;
        const allowed = allowlist.some(
          (rule) =>
            rule.loader === loader.name &&
            rule.module === moduleId &&
            (rule.namespaces ?? []).includes(ref.ns),
        );
        const id = `${loader.name}|${moduleId}|${ref.ns}`;
        if (allowed || reported.has(id)) continue;
        reported.add(id);
        loaderViolations.push(
          `${loader.name} (${constant}): ${moduleId} reads ${ref.text}, but "${ref.ns}" is not declared`,
        );
      }
    }
  }
}
if (loaderViolations.length > 0) {
  fail(
    "Lazy screens read i18n namespaces their loaders do not await (first render shows raw keys):\n" +
      `  ${loaderViolations.join("\n  ")}\n` +
      "Add the namespace to the loader's list, or, for a read that never runs on that screen, to lazyNamespaceAllowlist in bundle-budget.json with a reason.",
  );
}

console.log(`Within the startup budget of ${kb(limit)} gzip.`);
