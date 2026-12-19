/**
 * Forced-GC memory check (ADR-215): switching between threads must not keep
 * the thread views it left.
 *
 * With the React Compiler on, t3code's chat view kept every thread it had
 * shown: a memoised closure pinned its render's scope, and through it the
 * render before (t3code #36390). This opens several demo threads round after
 * round, forces a garbage collection through the DevTools protocol, and fails
 * when the live DOM nodes or the JS heap keep growing with the rounds.
 *
 * Usage: node scripts/memory-retention.mjs [demo-dist]
 *
 * `demo-dist` is a mock-mode build served under `/demo/`, as
 * `bun run --cwd apps/site build` leaves in apps/site/dist/demo. Chromium is
 * REIN_CHROMIUM, else Playwright's headless shell, else the system Chrome.
 */
import "./legacy-env.mjs";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { homedir } from "node:os";
import { extname, join, normalize, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const uiRoot = resolve(fileURLToPath(new URL("..", import.meta.url)));
const dist = resolve(process.argv[2] ?? join(uiRoot, "..", "site", "dist", "demo"));
const BASE_PATH = "/demo/";
/** Threads opened in each round, from the top of the sidebar. */
const THREADS = 6;
const WARMUP_ROUNDS = 2;
const ROUNDS = 8;
/**
 * What the rounds after warm-up may add. One retained thread view is
 * thousands of nodes and megabytes, so growth that scales with the rounds
 * fails, while the noise of caches settling does not.
 */
const MAX_NODE_GROWTH = 1_500;
const MAX_HEAP_GROWTH = 4 * 1024 * 1024;

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
  ".wasm": "application/wasm",
  ".webmanifest": "application/manifest+json",
};

function findChromium() {
  if (process.env.REIN_CHROMIUM) return process.env.REIN_CHROMIUM;
  const browsers = join(homedir(), ".cache", "ms-playwright");
  if (existsSync(browsers)) {
    for (const build of readdirSync(browsers).sort().reverse()) {
      if (!build.startsWith("chromium_headless_shell-")) continue;
      const candidate = join(
        browsers,
        build,
        "chrome-headless-shell-linux64",
        "chrome-headless-shell",
      );
      if (existsSync(candidate)) return candidate;
    }
  }
  for (const candidate of [
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
  ]) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error("No Chromium found; set REIN_CHROMIUM");
}

/** Serves the demo build under `/demo/`, with the app's routes falling back to its page. */
function serve() {
  const index = join(dist, "index.html");
  if (!existsSync(index)) {
    throw new Error(`${index} is missing; run \`bun run --cwd apps/site build\` first`);
  }
  const server = createServer((request, response) => {
    const path = decodeURIComponent(new URL(request.url ?? "/", "http://x").pathname);
    if (!path.startsWith(BASE_PATH)) {
      response.writeHead(302, { location: BASE_PATH });
      response.end();
      return;
    }
    const file = normalize(join(dist, path.slice(BASE_PATH.length)));
    const inside = file === dist || file.startsWith(dist + sep);
    const found = inside && existsSync(file) && statSync(file).isFile() ? file : index;
    response.writeHead(200, {
      "content-type": TYPES[extname(found)] ?? "application/octet-stream",
    });
    response.end(readFileSync(found));
  });
  return new Promise((resolveServer) => {
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      resolveServer({ server, origin: `http://127.0.0.1:${address.port}` });
    });
  });
}

/** Live DOM nodes and JS heap after a forced, repeated collection. */
async function measure(cdp) {
  for (let pass = 0; pass < 3; pass += 1) {
    await cdp.send("HeapProfiler.collectGarbage");
  }
  const { nodes } = await cdp.send("Memory.getDOMCounters");
  const { usedSize } = await cdp.send("Runtime.getHeapUsage");
  return { nodes, heap: usedSize };
}

const mb = (bytes) => `${(bytes / 1024 / 1024).toFixed(2)} MB`;

const { server, origin } = await serve();
const browser = await chromium.launch({ executablePath: findChromium() });
let failed = false;
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(`${origin}${BASE_PATH}t/thr_a?mock=1`);
  const rows = page.locator("[data-thread-id]");
  await rows.first().waitFor({ state: "visible", timeout: 30_000 });
  const ids = [];
  for (const id of await rows.evaluateAll((all) => all.map((row) => row.dataset.threadId))) {
    if (id && !ids.includes(id)) ids.push(id);
    if (ids.length === THREADS) break;
  }
  if (ids.length < 2) throw new Error(`the demo shows ${ids.length} thread(s); need at least 2`);

  const round = async () => {
    for (const id of ids) {
      await page.locator(`[data-thread-id="${id}"]`).first().click();
      await page.waitForFunction((want) => location.pathname.endsWith(`/t/${want}`), id);
      // The stream draws in frames after the route changes.
      await page.waitForTimeout(150);
    }
  };

  const cdp = await page.context().newCDPSession(page);
  for (let index = 0; index < WARMUP_ROUNDS; index += 1) await round();
  const before = await measure(cdp);
  for (let index = 0; index < ROUNDS; index += 1) await round();
  const after = await measure(cdp);

  const nodeGrowth = after.nodes - before.nodes;
  const heapGrowth = after.heap - before.heap;
  console.log(
    `${ids.length} threads × ${ROUNDS} rounds: DOM nodes ${before.nodes} → ${after.nodes} (${nodeGrowth >= 0 ? "+" : ""}${nodeGrowth}), ` +
      `JS heap ${mb(before.heap)} → ${mb(after.heap)} (${heapGrowth >= 0 ? "+" : ""}${mb(heapGrowth)})`,
  );
  if (errors.length > 0) {
    console.error(`Page errors:\n${errors.join("\n")}`);
    failed = true;
  }
  if (nodeGrowth > MAX_NODE_GROWTH) {
    console.error(
      `DOM nodes grew by ${nodeGrowth} (allowed ${MAX_NODE_GROWTH}): thread views are kept.`,
    );
    failed = true;
  }
  if (heapGrowth > MAX_HEAP_GROWTH) {
    console.error(
      `JS heap grew by ${mb(heapGrowth)} (allowed ${mb(MAX_HEAP_GROWTH)}): thread views are kept.`,
    );
    failed = true;
  }
} finally {
  await browser.close();
  server.close();
}
if (failed) process.exit(1);
console.log("Thread views are released.");
