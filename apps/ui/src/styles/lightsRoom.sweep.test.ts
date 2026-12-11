/**
 * The macOS traffic lights' room (`.q-lights-room`, ADR-133) is an empty
 * drag region over the top-left 90 × 60 of the window, above the app's own
 * rows. Anything clickable under it would drag the window instead, so no
 * control may ever sit there. This renders the real app (Vite, the real
 * stylesheets, the mock daemon) in Chromium as the macOS shell lays it out,
 * visits every screen whose first row can reach the window's top-left, with
 * the sidebar open and collapsed, at the default and the smallest window,
 * and measures every control's box against the room.
 *
 * It needs a Chromium: `REIN_CHROMIUM`, a Playwright build in
 * ~/.cache/ms-playwright, or a system Chrome (CI's runners have one). With
 * none it fails in CI and is skipped elsewhere.
 */

import { existsSync, readdirSync } from "node:fs";
import { createServer as createNetServer } from "node:net";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { type Browser, type BrowserContext, chromium, type Page } from "playwright-core";
import { createServer, type ViteDevServer } from "vite";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { NO_DRAG_LIST } from "@/lib/platform/windowChrome";

const uiRoot = resolve(fileURLToPath(new URL(".", import.meta.url)), "..", "..");

function findChromium(): string | null {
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

type Setup = "maximizePanel" | "fullPreview";

/** `shows`: the first row the screen must have rendered for the check to mean anything. */
type Screen = { name: string; path: string; setup?: Setup; shows?: string };

/**
 * Every screen whose first row can reach the window's top-left: the home
 * draft, threads in each state, the maximized right panel, the full
 * preview, the IDE, the pages with a page header or a phone-style top bar,
 * and the headerless panes (Settings, Welcome, approval).
 */
const SCREENS: Screen[] = [
  { name: "home draft", path: "/" },
  { name: "no threads", path: "/?scenario=empty" },
  { name: "thread", path: "/t/thr_a", shows: ".q-th-head" },
  { name: "thread loading", path: "/t/thr_a?scenario=loading" },
  { name: "thread offline", path: "/t/thr_a?scenario=offline" },
  { name: "thread failed", path: "/t/thr_e?scenario=error" },
  {
    name: "maximized right panel",
    path: "/t/thr_a",
    setup: "maximizePanel",
    shows: ".q-rp-max .q-rp-head",
  },
  { name: "full preview", path: "/t/thr_a", setup: "fullPreview", shows: ".q-pv-full-bar" },
  { name: "IDE", path: "/ide" },
  { name: "Add a computer", path: "/add", shows: ".q-ph-nav" },
  { name: "pairing", path: "/pairing", shows: ".q-ph-nav" },
  { name: "approve a computer", path: "/approve" },
  { name: "Welcome", path: "/welcome", shows: ".q-page" },
  { name: "pull requests", path: "/pulls", shows: ".q-page-head" },
  { name: "usage", path: "/usage", shows: ".q-page-head" },
  { name: "issues", path: "/issues" },
  { name: "memory", path: "/memory" },
  { name: "library", path: "/library/skills" },
  { name: "Settings", path: "/settings/general", shows: ".q-set-side" },
  { name: "computers", path: "/hosts" },
];

/** The default window, and the smallest the shell allows (tauri.conf.json). */
const WINDOWS = [
  { width: 1280, height: 800 },
  { width: 960, height: 600 },
];

const INTERACTIVE = NO_DRAG_LIST.join(",");

type Box = [number, number, number, number];
type Overlap = { control: string; box: Box };

/** The lights' room's box, and every visible control whose box meets it. */
function overlaps(
  page: Page,
  interactive: string,
): Promise<{ room: Box; hits: Overlap[]; chrome: string | null } | null> {
  return page.evaluate((selector) => {
    const room = document.querySelector(".q-lights-room");
    if (!room) return null;
    const r = room.getBoundingClientRect();
    const round = (b: DOMRect) => [b.left, b.top, b.width, b.height].map(Math.round) as Box;
    const out: Overlap[] = [];
    for (const el of document.querySelectorAll(selector)) {
      if (el === room || room.contains(el)) continue;
      const box = el.getBoundingClientRect();
      if (box.width === 0 || box.height === 0) continue;
      const style = getComputedStyle(el);
      if (style.visibility === "hidden" || style.pointerEvents === "none") continue;
      const meets =
        box.left < r.right && box.right > r.left && box.top < r.bottom && box.bottom > r.top;
      if (!meets) continue;
      const label =
        el.getAttribute("aria-label") ?? el.textContent?.trim().replace(/\s+/g, " ").slice(0, 40);
      out.push({
        control: `${el.tagName.toLowerCase()}${el.className && typeof el.className === "string" ? `.${el.className.split(/\s+/).slice(0, 3).join(".")}` : ""} "${label}"`,
        box: round(box),
      });
    }
    return { room: round(r), hits: out, chrome: document.documentElement.dataset.chrome ?? null };
  }, interactive);
}

/** Waits until the app has rendered and stopped adding controls. */
async function settle(page: Page): Promise<void> {
  await page.waitForSelector(".q-app", { timeout: 30_000 });
  let last = -1;
  for (let stable = 0, tries = 0; stable < 2 && tries < 40; tries++) {
    await page.waitForTimeout(120);
    const count = await page.evaluate(
      (selector) => document.querySelectorAll(selector).length,
      INTERACTIVE,
    );
    stable = count === last ? stable + 1 : 0;
    last = count;
  }
}

/**
 * Runs `body` in the page with the app's own modules: Vite serves the page
 * one instance of each. A string, so Vitest's transform leaves its
 * `import()` alone.
 */
function inApp<T>(page: Page, body: string): Promise<T> {
  return page.evaluate(`(async () => {
    const store = await import("/src/lib/store/appStore.ts");
    const router = await import("/src/lib/router.ts");
    const chrome = await import("/src/lib/platform/windowChrome.ts");
    ${body}
  })()`) as Promise<T>;
}

function run(page: Page, action: "sidebar" | Setup): Promise<void> {
  const body = {
    sidebar: "store.toggleSidebar();",
    maximizePanel: "store.togglePanelMaximized();",
    fullPreview: 'store.openPreview("README.md"); store.expandPreview();',
  }[action];
  return inApp(page, body);
}

function sidebarOpen(page: Page): Promise<boolean> {
  return inApp(page, "return store.getState().ui.layout.sidebarOpen;");
}

/**
 * Answers the mock account's new-device notices ("It's me", Approve), so a
 * screen's own header is its first row; fails if one stays.
 */
async function dismissNotices(page: Page): Promise<void> {
  const answer = page.locator(".q-device-notice .q-btn.secondary, .q-device-notice .q-btn.primary");
  for (let i = 0; i < 8 && (await answer.count()) > 0; i++) {
    await answer.first().click();
    await page.waitForTimeout(150);
  }
  expect(await page.locator(".q-device-notice").count(), "no notice is left").toBe(0);
}

const executable = findChromium();
const sweep = executable || process.env.CI ? describe : describe.skip;

sweep("the macOS traffic lights' room", () => {
  let server: ViteDevServer;
  let browser: Browser;
  let base: string;

  beforeAll(async () => {
    if (!executable) throw new Error("no Chromium found: set REIN_CHROMIUM");
    const port = await freePort();
    server = await createServer({
      root: uiRoot,
      configFile: join(uiRoot, "vite.config.ts"),
      mode: "development",
      logLevel: "error",
      server: { host: "127.0.0.1", port, strictPort: true, hmr: false },
    });
    await server.listen();
    base = `http://127.0.0.1:${port}`;
    browser = await chromium.launch({ executablePath: executable });
  }, 120_000);

  afterAll(async () => {
    await browser?.close();
    await server?.close();
  });

  function macWindow(size: { width: number; height: number }): Promise<BrowserContext> {
    return browser.newContext({ viewport: size });
  }

  /**
   * Loads `path`, or goes there inside the running app when `inPlace` (a
   * boot query such as `?scenario=` needs a fresh load).
   */
  async function open(page: Page, path: string, inPlace = false): Promise<void> {
    if (inPlace && !path.includes("?")) {
      await inApp(page, `store.navigate(router.parseRoute(${JSON.stringify(path)}));`);
    } else {
      await page.goto(`${base}${path}${path.includes("?") ? "&" : "?"}mock=1`);
    }
    await settle(page);
    // What bootWindowChrome does in the macOS shell (here the page is not in it).
    await inApp(
      page,
      `document.documentElement.dataset.chrome = "inset";
      if (!document.querySelector(".q-lights-room")) chrome.addLightsRoom();`,
    );
  }

  async function measure(page: Page, screen: Screen, found: string[], label: string) {
    for (const want of [true, false]) {
      if ((await sidebarOpen(page)) !== want) {
        await run(page, "sidebar");
        await settle(page);
      }
      // Fails (times out) if the screen never drew the row it is here for.
      if (want && screen.shows) {
        await page.locator(screen.shows).first().waitFor({ timeout: 15_000 });
      }
      const seen = await overlaps(page, INTERACTIVE);
      // The room is there, as the shell lays it out: 90 × 60 at the top left.
      expect(seen, `${screen.name}: the lights' room`).toMatchObject({
        chrome: "inset",
        room: [0, 0, 90, 60],
      });
      for (const hit of seen?.hits ?? []) {
        found.push(
          `${label} ${screen.name}, sidebar ${want ? "open" : "collapsed"}: ${hit.control} at ${hit.box.join(",")}`,
        );
      }
    }
  }

  it("never has a control under it, on any screen, sidebar open or collapsed", async () => {
    const found: string[] = [];
    for (const size of WINDOWS) {
      const context = await macWindow(size);
      const page = await context.newPage();
      // The mock signs in to its account on the first load; its notices show from the next.
      await open(page, "/");
      await open(page, "/t/thr_a");
      await page.waitForSelector(".q-device-notice", { timeout: 15_000 });
      // A screen set up by hand leaves the app changed: the next one loads afresh.
      let clean = true;
      for (const screen of SCREENS) {
        await open(page, screen.path, clean);
        clean = !screen.setup && !screen.path.includes("?");
        await dismissNotices(page);
        if (screen.setup) {
          await run(page, screen.setup);
          await settle(page);
        }
        await measure(page, screen, found, `${size.width}×${size.height}`);
      }
      await context.close();
    }
    expect(found).toEqual([]);
  }, 600_000);

  it("never has a control under it while a notice is the first row", async () => {
    const found: string[] = [];
    const context = await macWindow(WINDOWS[0] ?? { width: 1280, height: 800 });
    const page = await context.newPage();
    // The mock signs in to its account on the first load; the notice shows from the next.
    await open(page, "/");
    for (const screen of SCREENS.filter((s) =>
      ["thread", "Add a computer", "usage"].includes(s.name),
    )) {
      await open(page, screen.path);
      await page.waitForSelector(".q-device-notice", { timeout: 15_000 });
      await measure(page, screen, found, "with a notice,");
    }
    await context.close();
    expect(found).toEqual([]);
  }, 300_000);
});
