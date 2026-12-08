// Startup bundle report and budget (ADR-114).
//
//   node scripts/bundle-report.mjs [distDir]
//
// Sums what the built index.html loads before the app can draw anything: its
// module script, every modulepreload and every stylesheet. Prints raw and
// gzip sizes, then fails when the gzip total passes the budget in
// scripts/bundle-budget.json. Lazily loaded chunks (the editor, the terminal,
// Shiki's grammars) are not counted: they load when used.
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

const here = dirname(fileURLToPath(import.meta.url));
const dist = process.argv[2] ?? join(here, "..", "dist");
const budget = JSON.parse(readFileSync(join(here, "bundle-budget.json"), "utf8"));

const html = readFileSync(join(dist, "index.html"), "utf8");
const assets = new Set();
for (const match of html.matchAll(/<script[^>]*type="module"[^>]*src="([^"]+)"/g)) {
  assets.add(match[1]);
}
for (const match of html.matchAll(
  /<link[^>]*rel="(?:modulepreload|stylesheet)"[^>]*href="([^"]+)"/g,
)) {
  assets.add(match[1]);
}

const rows = [...assets]
  .filter((path) => path.startsWith("/assets/"))
  .map((path) => {
    const bytes = readFileSync(join(dist, path));
    return { path: path.slice("/assets/".length), raw: bytes.length, gzip: gzipSync(bytes).length };
  })
  .sort((left, right) => right.gzip - left.gzip);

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
  console.error(
    `Startup bundle is ${kb(total.gzip)} gzip, over its budget of ${kb(limit)}. ` +
      "Load the new code lazily, or raise scripts/bundle-budget.json in the same change and say why.",
  );
  process.exit(1);
}
console.log(`Within the startup budget of ${kb(limit)} gzip.`);
