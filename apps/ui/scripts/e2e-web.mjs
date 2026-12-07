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
 * - every spelling of `/app/`, the preview loader and `/demo/` the relay
 *   resolves (`/%61pp/`, `//app/`, `/./app/`, `/app%2Findex.html`, …)
 *   carries that area's policy;
 * - `/demo/` runs in a CSP sandbox on an opaque origin (`self.origin` is
 *   `"null"`), where the browser refuses it this origin's storage; it still
 *   boots, opens a thread and switches views, on its own and framed by the
 *   landing page;
 * - the app's demo switch (`/app/?connect=demo.example.com`) lands on the
 *   sandboxed `/demo/` (or, on a relay without one, stays put and says
 *   so), and `/app/` is still the real app afterwards, even
 *   with a stale demo record in its storage, whose old snapshot never
 *   overwrites newer settings;
 * - a `?connect=` that is no http(s) relay still boots, and one for another
 *   relay says where to go, on whatever screen it opened;
 * - a fresh tab opened with a `?pair=` whose only path is a plain `ws://`
 *   socket refuses it once, strips it, stores no pairing, and reloads clean;
 *   one with a truncated secret is refused the same way, and a
 *   `?token=&daemon=` link is dropped unread;
 * - the website's pages run under `script-src 'self'` with no violation;
 * - sign-in leaves for the provider with `<origin>/app/auth/callback`, which
 *   the relay accepts without it being listed in `redirect_uris`.
 *
 * A real sign-in and a machine list need the OrbitID harness
 * (`scripts/test-connect.sh --orbitid`) and a daemon; this does not do those.
 */
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { createServer as createHttpServer, request as httpRequest } from "node:http";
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

/** A GET with the path sent byte for byte (fetch would normalise it). */
function rawGet(origin, path) {
  const { hostname, port } = new URL(origin);
  return new Promise((ok, fail) => {
    const request = httpRequest({ hostname, port, path, method: "GET" }, (response) => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", (chunk) => {
        body += chunk;
      });
      response.on("end", () =>
        ok({ status: response.statusCode, headers: response.headers, body }),
      );
    });
    request.on("error", fail);
    request.end();
  });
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
    // Over TCP: initdb's temporary server answers on the socket only, then
    // restarts, so a socket probe can pass before the real server is up.
    () =>
      spawnSync("docker", ["exec", pgName, "pg_isready", "-h", "127.0.0.1", "-U", "rein"])
        .status === 0,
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
  for (const path of ["/", "/privacy/", "/terms/", "/nope"]) {
    const site = await fetch(`${origin}${path}`);
    const policy = site.headers.get("content-security-policy") ?? "";
    check(
      policy.includes("script-src 'self';") &&
        policy.includes("object-src 'none'") &&
        policy.includes("base-uri 'self'") &&
        policy.includes("frame-ancestors 'none'"),
      `${path} carries the site's policy`,
      policy,
    );
  }
  const demoHead = await fetch(`${origin}/demo/`);
  const demoPolicy = demoHead.headers.get("content-security-policy") ?? "";
  check(
    demoPolicy.startsWith("sandbox allow-scripts ") &&
      !demoPolicy.includes("allow-same-origin") &&
      demoPolicy.includes("script-src 'self' 'wasm-unsafe-eval'"),
    "/demo/ is sandboxed without allow-same-origin",
    demoPolicy,
  );
  check(demoHead.headers.get("access-control-allow-origin") === "*", "/demo/ files allow null");

  // Spellings the file service resolves to the same files keep their policy.
  const spellings = [
    ["/%61pp/", "app"],
    ["/app%2Findex.html", "app"],
    ["/app/%69ndex.html", "app"],
    ["/app/index%2Ehtml", "app"],
    ["//app/", "app"],
    ["/./app/", "app"],
    ["/%2E/app/", "app"],
    ["/app//t/thr_e2e", "app"],
    ["/app/preview-frame%2Ehtml", "loader"],
    ["/%61pp/preview-frame.html", "loader"],
    ["//app//preview-frame.html", "loader"],
    ["/./app/./preview%2Dframe.html", "loader"],
    ["/%64emo/", "demo"],
    ["//demo/", "demo"],
    ["/./demo/index%2Ehtml", "demo"],
  ];
  for (const [path, area] of spellings) {
    const response = await rawGet(origin, path);
    const policy = String(response.headers["content-security-policy"] ?? "");
    const served =
      area === "loader"
        ? response.body.includes("rein:preview-loader")
        : response.body.includes(`/${area}/assets/`);
    const right =
      area === "app"
        ? policy.includes("frame-ancestors 'none'") && !policy.startsWith("sandbox")
        : area === "loader"
          ? policy.startsWith("sandbox allow-scripts;")
          : policy.startsWith("sandbox allow-scripts allow-forms");
    check(
      response.status === 200 && served && right,
      `${path} serves the ${area} with its policy`,
      `${response.status} ${policy.slice(0, 60)}`,
    );
  }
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

  // A ?connect= that is no http(s) relay is ignored, and the app still boots (fix r2).
  for (const odd of ["mailto%3Arelay%40example.com", "javascript%3Aalert(1)"]) {
    await page.goto(`${origin}/app/?connect=${odd}`);
    await page.waitForSelector("#root > *", { timeout: 30_000 });
    check(
      await page
        .getByText("No computer connected")
        .first()
        .isVisible({ timeout: 10_000 })
        .catch(() => false),
      `/app/?connect=${odd} still boots`,
    );
  }

  // A ?connect= for another relay says, on whatever screen it opens, to open
  // that relay's own web app (fix r2).
  await page.goto(`${origin}/app/settings/hosts?connect=https%3A%2F%2Fother.example`);
  await page.waitForSelector("#root > *", { timeout: 30_000 });
  check(
    await page
      .getByText("https://other.example/app/")
      .first()
      .isVisible({ timeout: 10_000 })
      .catch(() => false),
    "another relay's ?connect= shows where to go instead, on any screen",
  );

  // A fresh tab opened with a direct pairing whose only path is a plain
  // ws:// socket: the link is stripped and refused once, nothing is stored,
  // and a reload is clean (fix r3).
  {
    const fresh = await browser.newContext();
    cleanups.push(() => fresh.close());
    const tab = await fresh.newPage();
    tab.on("console", (message) => {
      if (message.type() === "error" && message.text().includes("CSP violation")) {
        violations.push(`ws pairing tab: ${message.text()}`);
      }
    });
    tab.on("pageerror", (error) => violations.push(`ws pairing tab error: ${error.message}`));
    await fresh.addInitScript(() => {
      document.addEventListener("securitypolicyviolation", (event) => {
        console.error(`CSP violation: ${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    const hex = () => randomBytes(32).toString("hex");
    const wsPairing = `rein://pair?e=${encodeURIComponent("ws://192.168.1.20:47801")}&d=${hex()}&p=${hex()}`;
    const savedKeys = () =>
      tab.evaluate(
        () =>
          new Promise((ok) => {
            const open = indexedDB.open("rein-secrets");
            open.onerror = () => ok(["<unreadable>"]);
            open.onsuccess = () => {
              const db = open.result;
              if (!db.objectStoreNames.contains("records")) {
                db.close();
                ok([]);
                return;
              }
              const keys = db.transaction("records").objectStore("records").getAllKeys();
              keys.onsuccess = () => {
                db.close();
                ok(keys.result.map(String));
              };
              keys.onerror = () => ok(["<unreadable>"]);
            };
          }),
      );
    const pairingKeys = (keys) =>
      keys.filter((key) => key.startsWith("rein.secure.pairing") || key === "rein.secure.pending");
    await tab.goto(`${origin}/app/t/thr_e2e?pair=${encodeURIComponent(wsPairing)}`);
    await tab.waitForSelector("#root > *", { timeout: 30_000 });
    const refused = await tab
      .getByText("only opens encrypted connections")
      .first()
      .isVisible({ timeout: 10_000 })
      .catch(() => false);
    check(refused, "a ws:// ?pair= is refused with a message");
    check(
      !tab.url().includes("pair="),
      "a refused ?pair= is stripped from the address bar",
      tab.url(),
    );
    check(new URL(tab.url()).pathname === "/app/t/thr_e2e", "a refused ?pair= keeps the route");
    const firstKeys = await savedKeys();
    check(
      pairingKeys(firstKeys).length === 0,
      "a refused ?pair= keeps no pending pairing",
      JSON.stringify(firstKeys),
    );
    await tab.goto(`${origin}/app/`);
    await tab.waitForSelector("#root > *", { timeout: 30_000 });
    check(
      await tab
        .getByText("No computer connected")
        .first()
        .isVisible({ timeout: 10_000 })
        .catch(() => false),
      "after a refused ?pair= the app boots to No computer connected",
    );
    const reloadedKeys = await savedKeys();
    const again = await tab
      .getByText("only opens encrypted connections")
      .first()
      .isVisible()
      .catch(() => false);
    check(
      pairingKeys(reloadedKeys).length === 0 && !again,
      "a reload after a refused ?pair= is clean",
      JSON.stringify({ reloadedKeys, again }),
    );

    // A wss:// pairing with a truncated secret fails the same decoder Add a
    // computer uses, so boot refuses it before anything is stored.
    const truncated = `rein://pair?e=${encodeURIComponent("wss://atlas.example.ts.net")}&d=${hex()}&p=${hex().slice(0, 40)}`;
    await tab.goto(`${origin}/app/t/thr_e2e?pair=${encodeURIComponent(truncated)}`);
    await tab.waitForSelector("#root > *", { timeout: 30_000 });
    check(
      await tab
        .getByText("This pairing link is incomplete or damaged")
        .first()
        .isVisible({ timeout: 10_000 })
        .catch(() => false),
      "a wss:// ?pair= with a truncated secret is refused with a message",
    );
    const truncatedKeys = await savedKeys();
    check(
      !tab.url().includes("pair=") && pairingKeys(truncatedKeys).length === 0,
      "a truncated ?pair= is stripped and stores no pairing",
      JSON.stringify({ url: tab.url(), truncatedKeys }),
    );

    // The plaintext local-daemon bootstrap has no meaning here: dropped unread.
    await tab.goto(
      `${origin}/app/?token=${hex()}&daemon=${encodeURIComponent("wss://atlas.example/ws")}`,
    );
    await tab.waitForSelector("#root > *", { timeout: 30_000 });
    const daemonKeys = await savedKeys();
    check(
      !/token=|daemon=/.test(tab.url()) && !daemonKeys.includes("rein.token"),
      "a ?token=&daemon= link is stripped and its token never stored",
      JSON.stringify({ url: tab.url(), daemonKeys }),
    );
    await fresh.close();
  }

  for (const path of ["/app/settings/hosts", "/app/t/thr_e2e"]) {
    await page.goto(`${origin}${path}`);
    await page.waitForSelector("#root > *", { timeout: 30_000 });
    check(new URL(page.url()).pathname === path, `${path} stays put after a reload`, page.url());
  }

  // The demo runs on an opaque origin: the browser refuses it this origin's
  // storage, so it can neither read nor clear the app's, and it still works.
  await page.goto(`${origin}/app/`);
  await page.waitForSelector("#root > *");
  await page.evaluate(() => window.localStorage.setItem("rein.e2e", "app"));
  const demo = await context.newPage();
  demo.on("pageerror", (error) => violations.push(`demo page error: ${error.message}`));
  demo.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("CSP violation")) {
      violations.push(`demo: ${message.text()}`);
    }
  });
  // Before the app's own scripts: what the browser itself allows here.
  await demo.addInitScript(() => {
    const probe = (read) => {
      try {
        read();
        return "open";
      } catch (error) {
        return error?.name ?? String(error);
      }
    };
    window.__native = {
      origin: String(self.origin),
      localStorage: probe(() => window.localStorage.length),
      sessionStorage: probe(() => window.sessionStorage.length),
      indexedDB: probe(() => window.indexedDB.open("rein-e2e-probe")),
      cookie: probe(() => document.cookie),
    };
  });
  await demo.goto(`${origin}/demo/?mock=1`);
  await demo.waitForSelector("#root > *", { timeout: 30_000 });
  const native = await demo.evaluate(() => window.__native);
  check(native.origin === "null", "the demo's origin is opaque", JSON.stringify(native));
  check(
    native.localStorage === "SecurityError" &&
      native.sessionStorage === "SecurityError" &&
      native.indexedDB === "SecurityError" &&
      native.cookie === "SecurityError",
    "the browser refuses the demo this origin's storage",
    JSON.stringify(native),
  );
  const demoSees = await demo.evaluate(() => [
    window.localStorage.getItem("rein.e2e"),
    window.localStorage.getItem("/app/rein.e2e"),
    typeof window.indexedDB,
  ]);
  check(
    demoSees[0] === null && demoSees[1] === null && demoSees[2] === "undefined",
    "the demo runs on memory storage and sees none of the app's",
    JSON.stringify(demoSees),
  );
  await demo.evaluate(() => window.localStorage.clear());
  const sidebar = demo.getByRole("navigation", { name: "Threads" });
  await sidebar.locator(".q-inbox-active [role='option']").first().click({ timeout: 30_000 });
  await demo.waitForURL(/\/demo\/t\//, { timeout: 10_000 }).catch(() => {});
  check(
    new URL(demo.url()).pathname.startsWith("/demo/t/"),
    "the sandboxed demo opens a thread",
    demo.url(),
  );
  await demo.getByRole("tab", { name: "IDE" }).click();
  await demo.getByRole("tree", { name: "Workspace files" }).waitFor({ timeout: 10_000 });
  await demo.getByRole("tab", { name: "Thread" }).click();
  await demo.getByRole("button", { name: "Thread actions" }).first().waitFor({ timeout: 10_000 });
  check(true, "the sandboxed demo switches views");
  const raw = await context.newPage();
  await raw.goto(`${origin}/app/`);
  await raw.waitForSelector("#root > *");
  const appKeys = await raw.evaluate(() => [
    window.localStorage.getItem("rein.e2e"),
    Object.keys(window.localStorage),
  ]);
  check(appKeys[0] === "app", "the app's storage survives the demo", JSON.stringify(appKeys));

  // The demo switch in the app goes to the sandboxed demo and writes nothing;
  // the app stays the real app afterwards (fix r2).
  const switched = await context.newPage();
  switched.on("pageerror", (error) => violations.push(`switch page error: ${error.message}`));
  await switched.goto(`${origin}/app/?connect=demo.example.com`);
  await switched
    .waitForURL((address) => new URL(address).pathname === "/demo/", { timeout: 30_000 })
    .catch(() => {});
  check(
    new URL(switched.url()).pathname === "/demo/",
    "the app's demo switch lands on the sandboxed /demo/",
    switched.url(),
  );
  await switched.waitForSelector("#root > *", { timeout: 30_000 });
  check(
    (await switched.evaluate(() => String(self.origin))) === "null",
    "the demo it lands on is sandboxed",
  );
  await switched.goto(`${origin}/app/`);
  await switched.waitForSelector("#root > *", { timeout: 30_000 });
  const afterSwitch = await switched.evaluate(() => [
    window.localStorage.getItem("rein.demo"),
    document.querySelector("[data-testid='demo-banner']") !== null,
  ]);
  check(
    afterSwitch[0] === null && afterSwitch[1] === false,
    "the app is still the real app after the demo switch",
    JSON.stringify(afterSwitch),
  );
  check(
    await switched
      .getByText("No computer connected")
      .first()
      .isVisible()
      .catch(() => false),
    "the app boots to No computer connected after the demo switch",
  );
  // On a relay without /demo/ the switch stays put and says so (fix r3).
  await switched.route("**/demo/index.html", (route) =>
    route.fulfill({ status: 404, body: "", contentType: "text/html" }),
  );
  await switched.goto(`${origin}/app/?connect=demo.example.com`);
  await switched.waitForSelector("#root > *", { timeout: 30_000 });
  const noDemo = await switched
    .getByText("This relay doesn't host the demo.")
    .first()
    .isVisible({ timeout: 10_000 })
    .catch(() => false);
  check(
    noDemo && new URL(switched.url()).pathname === "/app/",
    "the demo switch stays put on a relay without /demo/",
    switched.url(),
  );
  await switched.unroute("**/demo/index.html");
  // Back to the plain app, so the reload below can't be the demo switch.
  await switched.goto(`${origin}/app/`);
  await switched.waitForSelector("#root > *", { timeout: 30_000 });

  // A demo record an earlier build left in the app's storage is removed,
  // and its older snapshot never overwrites what the app saved since (fix r3).
  await switched.evaluate(() => {
    window.localStorage.setItem(
      "rein.demo",
      JSON.stringify({
        phase: "active",
        previousConnectUrl: null,
        snapshot: { "rein.e2e": "old" },
      }),
    );
    window.localStorage.setItem("rein.e2e", "app");
    window.localStorage.setItem("rein.e2e.newer", "kept");
  });
  await switched.reload();
  await switched.waitForSelector("#root > *", { timeout: 30_000 });
  check(
    new URL(switched.url()).pathname === "/app/",
    "a stale demo record's reload stays in the app",
    switched.url(),
  );
  const stale = await switched.evaluate(() => [
    window.localStorage.getItem("rein.demo"),
    window.localStorage.getItem("rein.e2e"),
    document.querySelector("[data-testid='demo-banner']") !== null,
    window.localStorage.getItem("rein.e2e.newer"),
  ]);
  check(
    stale[0] === null && stale[2] === false,
    "a stale demo record never runs the demo in the app",
    JSON.stringify(stale),
  );
  check(
    stale[1] === "app" && stale[3] === "kept",
    "a stale demo record's snapshot never overwrites newer settings",
    JSON.stringify(stale),
  );
  await switched.close();

  // The landing page and the legal pages under the site's policy, and the
  // landing page's live demo frame.
  const landing = await context.newPage();
  const siteViolations = [];
  landing.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("CSP violation")) {
      siteViolations.push(`${landing.url()}: ${message.text()}`);
    }
  });
  landing.on("pageerror", (error) => siteViolations.push(`page error: ${error.message}`));
  for (const path of ["/privacy/", "/terms/"]) {
    await landing.goto(`${origin}${path}`);
    await landing.waitForSelector("#root > *", { timeout: 30_000 });
  }
  await landing.goto(`${origin}/`);
  await landing.waitForSelector("#root > *", { timeout: 30_000 });
  await landing.getByRole("radio", { name: "Live demo" }).click();
  const frame = landing.frameLocator("iframe.s-frame-live");
  await frame.locator("#root > *").first().waitFor({ timeout: 30_000 });
  const framedOrigin = await landing
    .frames()
    .find((child) => child.url().includes("/demo/"))
    ?.evaluate(() => String(self.origin));
  check(framedOrigin === "null", "the landing page frames the sandboxed demo", framedOrigin);
  check(
    siteViolations.length === 0,
    "the site's pages run under their policy",
    siteViolations.join("; "),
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
