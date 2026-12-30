/**
 * What the Chromium sweeps share (`*.sweep.test.ts`): they render the real
 * app (Vite, the real stylesheets, the mock daemon) in a Chromium and
 * measure it. A sweep needs `REIN_CHROMIUM`, a Playwright build in
 * ~/.cache/ms-playwright, or a system Chrome (CI's runners have one); with
 * none it fails in CI and is skipped elsewhere (`sweepOrSkip`).
 */

import { existsSync, readdirSync } from "node:fs";
import { createServer as createNetServer } from "node:net";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { type Browser, chromium, type Page } from "playwright-core";
import { createServer, type ViteDevServer } from "vite";
import { describe } from "vitest";

export const uiRoot = resolve(fileURLToPath(new URL(".", import.meta.url)), "..", "..");

export function findChromium(): string | null {
  const fromEnv = process.env.REIN_CHROMIUM ?? process.env.CHROME_BIN;
  if (fromEnv && existsSync(fromEnv)) return fromEnv;
  const builds = join(homedir(), ".cache", "ms-playwright");
  if (existsSync(builds)) {
    for (const build of readdirSync(builds).sort().reverse()) {
      const candidates = build.startsWith("chromium_headless_shell-")
        ? [join(builds, build, "chrome-headless-shell-linux64", "chrome-headless-shell")]
        : build.startsWith("chromium-")
          ? [
              join(builds, build, "chrome-linux64", "chrome"),
              join(builds, build, "chrome-linux", "chrome"),
            ]
          : [];
      const found = candidates.find((path) => existsSync(path));
      if (found) return found;
    }
  }
  const system = [
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  ];
  return system.find((path) => existsSync(path)) ?? null;
}

/** The Chromium a sweep runs in, found once. */
export const sweepChromium = findChromium();

/** `describe` where a sweep can run (or must, in CI), `describe.skip` elsewhere. */
export const sweepOrSkip = sweepChromium || process.env.CI ? describe : describe.skip;

function freePort(): Promise<number> {
  return new Promise((resolvePort, reject) => {
    const server = createNetServer();
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      const port = typeof address === "object" && address ? address.port : 0;
      server.close(() => resolvePort(port));
    });
  });
}

/** The app on a Vite dev server, and a Chromium to load it in. */
export type SweepApp = { base: string; browser: Browser; close(): Promise<void> };

/**
 * `scrollbars`: draw the classic ones that take room, as Windows and most Linux
 * desktops do. Headless Chromium hides them otherwise.
 */
export async function startSweepApp({ scrollbars = false } = {}): Promise<SweepApp> {
  if (!sweepChromium) throw new Error("no Chromium found: set REIN_CHROMIUM");
  const port = await freePort();
  const server: ViteDevServer = await createServer({
    root: uiRoot,
    configFile: join(uiRoot, "vite.config.ts"),
    mode: "development",
    logLevel: "error",
    server: { host: "127.0.0.1", port, strictPort: true, hmr: false },
  });
  await server.listen();
  const browser = await chromium.launch({
    executablePath: sweepChromium,
    ...(scrollbars ? { ignoreDefaultArgs: ["--hide-scrollbars"] } : {}),
  });
  return {
    base: `http://127.0.0.1:${port}`,
    browser,
    async close() {
      await browser.close();
      await server.close();
    },
  };
}

/** The longest `settle` waits, on a busy machine: for the first match, then for quiet. */
const SETTLE_MS = 15_000;

/**
 * Waits until the app has rendered at least one element matching `selector` and
 * stopped adding or removing any. Fails, naming the selector, when none came or
 * their number never held: what is measured on such a page says nothing. A check
 * that expects nothing there has no use for this; wait for what the page does show.
 */
export async function settle(page: Page, selector: string): Promise<void> {
  await page.waitForSelector(".q-app", { timeout: 30_000 });
  const until = Date.now() + SETTLE_MS;
  let last = 0;
  for (let stable = 0; stable < 2; ) {
    if (Date.now() > until) {
      const what = last > 0 ? `still changes (${last} now)` : "is not there";
      throw new Error(`the page at ${page.url()} never settled: ${selector} ${what}`);
    }
    await page.waitForTimeout(120);
    const count = await page.evaluate((s) => document.querySelectorAll(s).length, selector);
    stable = count > 0 && count === last ? stable + 1 : 0;
    last = count;
  }
}

/**
 * Runs `body` in the page with the app's own modules (`store`, `router`,
 * `chrome`): Vite serves the page one instance of each. A string, so
 * Vitest's transform leaves its `import()` alone.
 */
export function inApp<T>(page: Page, body: string): Promise<T> {
  return page.evaluate(`(async () => {
    const store = await import("/src/lib/store/appStore.ts");
    const router = await import("/src/lib/router.ts");
    const chrome = await import("/src/lib/platform/windowChrome.ts");
    ${body}
  })()`) as Promise<T>;
}
