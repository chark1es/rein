#!/usr/bin/env node
/**
 * End-to-end check of the hosted web app (ADR-098) behind a real relay.
 *
 *   bun run --cwd apps/site build && bun run --cwd apps/web build
 *   node apps/ui/scripts/e2e-web.mjs
 *
 * Starts Postgres in Docker, a stand-in OIDC issuer (discovery and an empty
 * JWKS; it never signs anyone in), and `rein-connect` with a web directory
 * holding the website, `/demo/` and `/app/`, exactly as the site image lays
 * it out. Then, in headless Chromium:
 *
 * - `/app/` boots under its Content-Security-Policy with no violation, the
 *   bundled fonts load, and WebAssembly compiles;
 * - deep links (`/app/settings/hosts`, `/app/t/<id>`, `/app/add`) reload;
 * - the manifest is served and points inside `/app/`;
 * - the preview loader renders a document whose script runs;
 * - `/app/` and `/demo/` keep their storage apart;
 * - sign-in leaves for the provider with `<origin>/app/auth/callback`, which
 *   the relay accepts without it being listed in `redirect_uris`.
 *
 * A real sign-in and a machine list need the OrbitID harness
 * (`scripts/test-connect.sh --orbitid`) and a daemon; this does not do those.
 */
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { createServer as createHttpServer } from "node:http";
import { createServer } from "node:net";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const targetDir = process.env.CARGO_TARGET_DIR ?? join(root, "target");
const relayBin = join(targetDir, "debug", "rein-connect");
const siteDist = join(root, "apps/site/dist");
const webDist = join(root, "apps/web/dist");

for (const [path, hint] of [
  [relayBin, "cargo build -p rein-connect --bin rein-connect"],
  [join(siteDist, "index.html"), "bun run --cwd apps/site build"],
  [join(webDist, "index.html"), "bun run --cwd apps/web build"],
]) {
  if (!existsSync(path)) {
    console.error(`missing ${path}; run: ${hint}`);
    process.exit(1);
  }
}

function freePort() {
  return new Promise((ok, fail) => {
    const server = createServer();
    server.once("error", fail);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => ok(port));
    });
  });
}

function findChromium() {
  const browsers = process.env.PLAYWRIGHT_BROWSERS_PATH ?? join(homedir(), ".cache/ms-playwright");
  if (existsSync(browsers)) {
    for (const build of readdirSync(browsers).sort().reverse()) {
      for (const layout of [
        ["chrome-headless-shell-linux64", "chrome-headless-shell"],
        ["chrome-linux64", "chrome"],
        ["chrome-linux", "chrome"],
      ]) {
        const candidate = join(browsers, build, ...layout);
        if (existsSync(candidate)) return candidate;
      }
    }
  }
  return chromium.executablePath();
}

async function waitFor(check, what, timeoutMs = 60_000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    try {
      if (await check()) return;
    } catch {
      // Not up yet.
    }
    if (Date.now() > until) throw new Error(`timed out waiting for ${what}`);
    await new Promise((ok) => setTimeout(ok, 250));
  }
}

const failures = [];
function check(condition, label, detail = "") {
  if (condition) console.log(`ok   ${label}`);
  else {
    console.log(`FAIL ${label}${detail ? `: ${detail}` : ""}`);
    failures.push(label);
  }
}

const cleanups = [];
async function cleanup() {
  for (const step of cleanups.reverse()) {
    try {
      await step();
    } catch {
      // Best effort.
    }
  }
}

try {
  // --- Postgres -----------------------------------------------------------
  const pgPort = await freePort();
  const pgName = `rein-e2e-web-${process.pid}`;
  const pgPassword = randomBytes(12).toString("hex");
  const docker = spawnSync(
    "docker",
    [
      "run",
      "-d",
      "--rm",
      "--name",
      pgName,
      "-e",
      `POSTGRES_PASSWORD=${pgPassword}`,
      "-e",
      "POSTGRES_USER=rein",
      "-e",
      "POSTGRES_DB=rein",
      "-p",
      `127.0.0.1:${pgPort}:5432`,
      "postgres:17",
    ],
    { encoding: "utf8" },
  );
  if (docker.status !== 0) throw new Error(`docker run failed: ${docker.stderr}`);
  cleanups.push(() => spawnSync("docker", ["rm", "-f", pgName]));
  await waitFor(
    () => spawnSync("docker", ["exec", pgName, "pg_isready", "-U", "rein"]).status === 0,
    "postgres",
  );

  // --- Stand-in OIDC issuer -------------------------------------------------
  const oidcPort = await freePort();
  const issuer = `http://127.0.0.1:${oidcPort}`;
  const oidc = createHttpServer((request, response) => {
    if (request.url === "/.well-known/openid-configuration") {
      response.setHeader("content-type", "application/json");
      response.end(
        JSON.stringify({
          issuer,
          authorization_endpoint: `${issuer}/authorize`,
          token_endpoint: `${issuer}/token`,
          jwks_uri: `${issuer}/jwks`,
          response_types_supported: ["code"],
          subject_types_supported: ["public"],
          id_token_signing_alg_values_supported: ["RS256"],
          code_challenge_methods_supported: ["S256"],
        }),
      );
      return;
    }
    if (request.url === "/jwks") {
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify({ keys: [] }));
      return;
    }
    response.statusCode = 404;
    response.end();
  });
  await new Promise((ok) => oidc.listen(oidcPort, "127.0.0.1", ok));
  cleanups.push(() => new Promise((ok) => oidc.close(ok)));

  // --- The relay, serving the site image's layout ---------------------------
  const webDir = mkdtempSync(
    join(process.env.TMPDIR ?? join(homedir(), ".cache"), "rein-e2e-web-"),
  );
  cleanups.push(() => rmSync(webDir, { recursive: true, force: true }));
  cpSync(siteDist, webDir, { recursive: true });
  mkdirSync(join(webDir, "app"), { recursive: true });
  cpSync(webDist, join(webDir, "app"), { recursive: true });

  const relayPort = await freePort();
  const origin = `http://127.0.0.1:${relayPort}`;
  const relay = spawn(relayBin, [], {
    env: {
      ...process.env,
      REIN_CONNECT_MODE: "self_hosted",
      REIN_CONNECT_ALLOW_INSECURE: "true",
      REIN_CONNECT_BIND: `127.0.0.1:${relayPort}`,
      REIN_CONNECT_PUBLIC_BASE_URL: origin,
      REIN_CONNECT_DATABASE_URL: `postgres://rein:${pgPassword}@127.0.0.1:${pgPort}/rein`,
      REIN_CONNECT_KEK: randomBytes(32).toString("hex"),
      REIN_CONNECT_WEB_DIR: webDir,
      // `/app/auth/callback` is deliberately not listed: the relay accepts
      // it on its own URL because the web directory holds the app.
      REIN_CONNECT_OIDC_PROVIDERS: JSON.stringify([
        {
          id: "stand-in",
          display_name: "Stand-in",
          issuer,
          client_id: "e2e-web",
          scopes: ["openid", "profile", "email", "offline_access"],
          redirect_uris: ["rein://callback"],
          device_grant: false,
        },
      ]),
      RUST_LOG: process.env.RUST_LOG ?? "warn",
    },
    stdio: ["ignore", "inherit", "inherit"],
  });
  cleanups.push(() => relay.kill("SIGTERM"));
  await waitFor(async () => (await fetch(`${origin}/healthz`)).ok, "relay", 90_000);

  // --- HTTP-level checks ---------------------------------------------------
  const app = await fetch(`${origin}/app/`);
  const csp = app.headers.get("content-security-policy") ?? "";
  check(app.status === 200, "/app/ is served", String(app.status));
  check(csp.includes("script-src 'self' 'wasm-unsafe-eval'"), "/app/ carries the app CSP", csp);
  check(app.headers.get("referrer-policy") === "no-referrer", "/app/ sends no referrer");
  const site = await fetch(`${origin}/`);
  check(!site.headers.has("content-security-policy"), "/ keeps its own headers");
  for (const path of ["/app/settings/hosts", "/app/t/thr_e2e", "/app/auth/callback", "/app/add"]) {
    const response = await fetch(`${origin}${path}`);
    const body = await response.text();
    check(
      response.status === 200 && body.includes("/app/assets/"),
      `${path} reloads into the app`,
      String(response.status),
    );
  }
  const manifest = await fetch(`${origin}/app/manifest.webmanifest`);
  const manifestBody = await manifest.json();
  check(
    manifest.ok && manifestBody.start_url === "/app/" && manifestBody.scope === "/app/",
    "the manifest installs at /app/",
    manifest.headers.get("content-type") ?? "",
  );
  const wasmFile = readdirSync(join(webDist, "assets")).find((file) => file.endsWith(".wasm"));
  const wasm = await fetch(`${origin}/app/assets/${wasmFile}`);
  check(
    wasm.headers.get("content-type") === "application/wasm",
    "WebAssembly is served as application/wasm",
    wasm.headers.get("content-type") ?? "",
  );
  const loader = await fetch(`${origin}/app/preview-frame.html`);
  check(
    (loader.headers.get("content-security-policy") ?? "").startsWith("sandbox allow-scripts;"),
    "the preview loader is sandboxed",
  );

  // --- Browser ---------------------------------------------------------------
  const browser = await chromium.launch({ executablePath: findChromium(), headless: true });
  cleanups.push(() => browser.close());
  const context = await browser.newContext();
  const violations = [];
  await context.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (event) => {
      console.error(`CSP violation: ${event.violatedDirective} ${event.blockedURI}`);
    });
  });
  const page = await context.newPage();
  page.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("CSP violation")) {
      violations.push(message.text());
    }
  });
  page.on("pageerror", (error) => violations.push(`page error: ${error.message}`));

  await page.goto(`${origin}/app/`);
  await page.waitForSelector("#root > *", { timeout: 30_000 });
  const noComputer = await page
    .getByText("No computer connected")
    .first()
    .isVisible()
    .catch(() => false);
  check(noComputer, "/app/ boots to No computer connected");
  check(
    await page
      .getByText("Download rein")
      .first()
      .isVisible()
      .catch(() => false),
    "the empty state links to the downloads",
  );
  const fonts = await page.evaluate(async () => {
    await document.fonts.ready;
    return [...document.fonts].filter((face) => face.status === "loaded").map((f) => f.family);
  });
  check(
    fonts.some((family) => family.includes("Geist")),
    "bundled fonts load under the CSP",
    fonts.join(", "),
  );
  const compiled = await page.evaluate(async (url) => {
    try {
      await WebAssembly.compile(await (await fetch(url)).arrayBuffer());
      return "ok";
    } catch (error) {
      return String(error);
    }
  }, `/app/assets/${wasmFile}`);
  check(compiled === "ok", "WebAssembly compiles under the CSP", compiled);

  const preview = await page.evaluate(
    () =>
      new Promise((ok) => {
        const frame = document.createElement("iframe");
        frame.sandbox.add("allow-scripts");
        frame.src = "/app/preview-frame.html";
        const timer = setTimeout(() => ok("timeout"), 10_000);
        addEventListener("message", (event) => {
          if (event.source !== frame.contentWindow) return;
          if (event.data?.type === "rein:preview-loader") {
            frame.contentWindow.postMessage(
              {
                type: "rein:preview-document",
                html: "<!doctype html><p>hi</p><script>parent.postMessage({type:'ran', origin: String(self.origin), storage: (() => { try { return typeof localStorage.length; } catch { return 'blocked'; } })()}, '*')</script>",
              },
              "*",
            );
          } else if (event.data?.type === "ran") {
            clearTimeout(timer);
            ok(JSON.stringify(event.data));
          }
        });
        document.body.appendChild(frame);
      }),
  );
  check(
    preview.includes('"origin":"null"') && preview.includes('"storage":"blocked"'),
    "a preview's script runs on an opaque origin without storage",
    preview,
  );

  for (const path of ["/app/settings/hosts", "/app/t/thr_e2e"]) {
    await page.goto(`${origin}${path}`);
    await page.waitForSelector("#root > *", { timeout: 30_000 });
    check(new URL(page.url()).pathname === path, `${path} stays put after a reload`, page.url());
  }

  // Storage: the app's keys are under /app/, the demo's under /demo/.
  await page.goto(`${origin}/app/`);
  await page.waitForSelector("#root > *");
  await page.evaluate(() => window.localStorage.setItem("rein.e2e", "app"));
  const demo = await context.newPage();
  await demo.goto(`${origin}/demo/`);
  await demo.waitForSelector("#root > *", { timeout: 30_000 });
  const demoSees = await demo.evaluate(() => window.localStorage.getItem("rein.e2e"));
  await demo.evaluate(() => window.localStorage.clear());
  const raw = await context.newPage();
  await raw.goto(`${origin}/privacy/`);
  const keys = await raw.evaluate(() => Object.keys(window.localStorage));
  check(demoSees === null, "the demo cannot read the app's storage");
  check(keys.includes("/app/rein.e2e"), "the demo's clear leaves the app's keys", keys.join(", "));
  check(
    keys.every((key) => key.startsWith("/app/") || key.startsWith("/demo/")),
    "every key the two builds wrote is namespaced",
    keys.join(", "),
  );

  // Sign-in leaves for the provider with the callback under /app/.
  const authorize = new Promise((ok) => {
    page.route(`${issuer}/authorize**`, (route) => {
      ok(route.request().url());
      route.fulfill({ status: 200, body: "stand-in" });
    });
  });
  await page.goto(`${origin}/app/add`);
  const provider = page.getByRole("button", { name: /Stand-in/ }).first();
  await provider.waitFor({ timeout: 30_000 });
  await provider.click();
  const url = new URL(
    await Promise.race([
      authorize,
      new Promise((ok) => setTimeout(() => ok("about:blank"), 20_000)),
    ]),
  );
  check(
    url.searchParams.get("redirect_uri") === `${origin}/app/auth/callback`,
    "sign-in returns through /app/auth/callback",
    url.toString(),
  );

  check(violations.length === 0, "no CSP violations or page errors", violations.join("; "));
} catch (error) {
  console.error(error);
  failures.push(String(error));
} finally {
  await cleanup();
}

if (failures.length) {
  console.error(`\n${failures.length} check(s) failed`);
  process.exit(1);
}
console.log("\nall hosted web app checks passed");
