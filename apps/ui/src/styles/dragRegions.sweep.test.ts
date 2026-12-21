/**
 * The Windows and Linux title bar (ADR-131, ADR-137): the app's top row is
 * the window's title bar, so a press anywhere on it either moves the window
 * (an empty part of a drag region, `inDragRegion`) or reaches a control. A
 * dead spot, neither, is a title bar that will not drag there. This renders
 * the real app in Chromium as the Windows and Linux shell lays it out
 * (`data-chrome="controls"`), visits every screen, sidebar open and
 * collapsed, at the default window (and the ones that change shape at the
 * smallest), with and without a notice as the first row, and asks
 * `elementFromPoint` what a press lands on at every point of the top row,
 * every 4 px across and down its whole height: from just under the
 * window's edge to the last pixel of the row (the drag region under the
 * window's edge at that column, a 60 px header, the 44 px phone-style bar
 * some pages keep on desktop, or a notice), never past `--header-height`.
 *
 * It needs a Chromium (see `chromiumSweep.ts`).
 */

import type { Page } from "playwright-core";
import { afterAll, beforeAll, expect, it } from "vitest";

import { NO_DRAG_LIST } from "@/lib/platform/windowChrome";
import { inApp, type SweepApp, settle, startSweepApp, sweepOrSkip } from "@/test/chromiumSweep";

const INTERACTIVE = NO_DRAG_LIST.join(",");

type Setup = "maximizePanel" | "fullPreview" | "openPanel";
type Screen = { name: string; path: string; setup?: Setup; shows?: string };

/** Every screen, as lightsRoom.sweep.test.ts visits them, plus the right panel open beside a thread. */
const SCREENS: Screen[] = [
  { name: "home draft", path: "/" },
  { name: "no threads", path: "/?scenario=empty" },
  { name: "thread", path: "/t/thr_a", shows: ".q-th-head" },
  { name: "thread loading", path: "/t/thr_a?scenario=loading" },
  { name: "thread offline", path: "/t/thr_a?scenario=offline" },
  { name: "thread failed", path: "/t/thr_e?scenario=error" },
  { name: "right panel beside a thread", path: "/t/thr_a", setup: "openPanel", shows: ".q-rp" },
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

/**
 * The default window with every screen, and the smallest the shell allows
 * (tauri.conf.json) with the screens whose top row changes shape there: a
 * page header's actions take a second row, a thread header and the panel
 * beside it narrow.
 */
const WINDOWS = [
  { width: 1280, height: 800, screens: null },
  {
    width: 960,
    height: 600,
    screens: ["thread", "right panel beside a thread", "pull requests", "usage", "Settings"],
  },
];

/** A run of samples on one line that land on neither a drag region nor a control. */
type Dead = { y: number; from: number; to: number; on: string };

/**
 * Samples the whole top row every 4 px across and down, plus its last
 * pixel row, and returns the dead runs on each line. A column's top row
 * ends where the drag region under the window's edge there ends (a control
 * in it, or the window's buttons over it, do not end it), and never past
 * `--header-height`. The window's own buttons (`.q-winctl`) are controls.
 */
function deadSpots(page: Page): Promise<{ chrome: string | null; dead: Dead[] }> {
  return inApp(
    page,
    `const interactive = ${JSON.stringify(INTERACTIVE)};
    const describe = (el) => {
      const cls = typeof el.className === "string" ? el.className.trim().split(/\\s+/) : [];
      const own = el.tagName.toLowerCase() + (cls[0] ? "." + cls.slice(0, 2).join(".") : "");
      const up = el.parentElement;
      const parent = up && typeof up.className === "string" ? up.className.trim().split(/\\s+/)[0] : "";
      return parent ? own + " in ." + parent : own;
    };
    const header = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--header-height"));
    if (!(header > 0)) throw new Error("no --header-height");
    /** Where a column's top row ends: the drag region under the window's edge, at most the header's height. */
    const rowBottom = (x) => {
      for (const el of document.elementsFromPoint(x, 2)) {
        const region = el.closest(chrome.DRAG_REGIONS);
        if (region) return Math.min(header, Math.floor(region.getBoundingClientRect().bottom));
      }
      return header;
    };
    /** What a press at (x, y) lands on, or null if it drags or reaches a control. */
    const deadAt = (x, y) => {
      const el = document.elementFromPoint(x, y);
      const ok =
        el === null ||
        chrome.inDragRegion(el) ||
        el.closest(interactive) !== null ||
        el.closest(".q-winctl") !== null;
      return ok ? null : describe(el);
    };
    const lines = new Map();
    let rows = 0;
    for (let x = 2; x < window.innerWidth - 1; x += 4) {
      const bottom = rowBottom(x);
      const ys = [];
      for (let y = 2; y < bottom - 1; y += 4) ys.push(y);
      ys.push(bottom - 1);
      rows = Math.max(rows, bottom);
      for (const y of ys) {
        const on = deadAt(x, y);
        if (!on) continue;
        if (!lines.has(y)) lines.set(y, []);
        lines.get(y).push({ x, on });
      }
    }
    if (rows < 40) throw new Error("the top row is only " + rows + " px tall");
    const dead = [];
    for (const [y, points] of [...lines].sort((a, b) => a[0] - b[0])) {
      let run = null;
      for (const { x, on } of points) {
        if (run && run.on === on && x === run.to + 4) run.to = x;
        else {
          if (run) dead.push(run);
          run = { y, from: x, to: x, on };
        }
      }
      if (run) dead.push(run);
    }
    return { chrome: document.documentElement.dataset.chrome ?? null, dead };`,
  );
}

sweepOrSkip("the Windows and Linux title bar", () => {
  let app: SweepApp;

  beforeAll(async () => {
    app = await startSweepApp();
  }, 120_000);

  afterAll(async () => {
    await app?.close();
  });

  async function open(page: Page, path: string, inPlace = false): Promise<void> {
    if (inPlace && !path.includes("?")) {
      await inApp(page, `store.navigate(router.parseRoute(${JSON.stringify(path)}));`);
    } else {
      await page.goto(`${app.base}${path}${path.includes("?") ? "&" : "?"}mock=1`);
    }
    await settle(page, INTERACTIVE);
    // What bootWindowChrome does in the Windows and Linux shell (here the page is not in it).
    await inApp(page, `document.documentElement.dataset.chrome = "controls";`);
  }

  function run(page: Page, action: "sidebar" | Setup): Promise<void> {
    const body = {
      sidebar: "store.toggleSidebar();",
      openPanel: "if (!store.getState().ui.layout.panelOpen) store.togglePanel();",
      maximizePanel: "store.togglePanelMaximized();",
      fullPreview: 'store.openPreview("README.md"); store.expandPreview();',
    }[action];
    return inApp(page, body);
  }

  async function measure(page: Page, screen: Screen, found: string[], label: string) {
    // The panel beside a thread takes the sidebar's room (`claimPanelRoom`):
    // that screen is measured with the sidebar collapsed.
    const passes = screen.setup === "openPanel" ? [false] : [true, false];
    for (const want of passes) {
      const open = await inApp<boolean>(page, "return store.getState().ui.layout.sidebarOpen;");
      if (open !== want) {
        await run(page, "sidebar");
        await settle(page, INTERACTIVE);
      }
      if (screen.setup === "openPanel") {
        await run(page, "openPanel");
        await settle(page, INTERACTIVE);
      }
      if (screen.shows && (want || screen.setup === "openPanel")) {
        await page.locator(screen.shows).first().waitFor({ timeout: 15_000 });
      }
      const seen = await deadSpots(page);
      expect(seen.chrome, `${screen.name}: the frame`).toBe("controls");
      for (const spot of seen.dead) {
        found.push(
          `${label} ${screen.name}, sidebar ${want ? "open" : "collapsed"}: y=${spot.y} x=${spot.from}-${spot.to} on ${spot.on}`,
        );
      }
    }
  }

  async function answerNotices(page: Page): Promise<void> {
    const answer = page.locator(
      ".q-device-notice .q-btn.secondary, .q-device-notice .q-btn.primary",
    );
    for (let i = 0; i < 8 && (await answer.count()) > 0; i++) {
      await answer.first().click();
      await page.waitForTimeout(150);
    }
  }

  it("drags or reaches a control from every point of the top row, on every screen", async () => {
    const found: string[] = [];
    for (const { screens, ...size } of WINDOWS) {
      const context = await app.browser.newContext({ viewport: size });
      const page = await context.newPage();
      await open(page, "/");
      let clean = true;
      for (const screen of SCREENS.filter((s) => !screens || screens.includes(s.name))) {
        await open(page, screen.path, clean);
        clean = !screen.setup && !screen.path.includes("?");
        await answerNotices(page);
        if (screen.setup) {
          await run(page, screen.setup);
          await settle(page, INTERACTIVE);
        }
        await measure(page, screen, found, `${size.width}×${size.height}`);
      }
      await context.close();
    }
    expect(found).toEqual([]);
  }, 600_000);

  it("drags or reaches a control from every point of the top row while a notice floats under it", async () => {
    const found: string[] = [];
    const context = await app.browser.newContext({ viewport: { width: 1280, height: 800 } });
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
