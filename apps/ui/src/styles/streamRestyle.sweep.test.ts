/**
 * A streamed reply adds blocks to the thread many times a second. Each
 * insertion should restyle the new block and little else. A `:has()` whose
 * subject is an ancestor of the stream (`.q-app:has(.q-side)`) makes Blink
 * re-check that ancestor on every insertion; it cannot tell which `:has()`
 * rule changed, so it restyles every element any `:has()` rule's right-hand
 * side names (each sidebar row's title and time, every `[data-slot]` and
 * `.q-btn` in the thread), and that grows with the thread (WP32,
 * t3code #50489/#15265). This renders the real app (Vite, the real
 * stylesheets, the mock daemon) in Chromium, appends blocks to the last reply
 * as a stream does, and counts the elements each style recalculation touched
 * (the trace's `UpdateLayoutTree` events, DevTools' "Recalculate style").
 *
 * It needs a Chromium (see chromiumSweep.ts); with none it fails in CI and is
 * skipped elsewhere.
 */

import type { Page } from "playwright-core";
import { afterAll, beforeAll, expect, it } from "vitest";

import { inApp, type SweepApp, settle, startSweepApp, sweepOrSkip } from "@/test/chromiumSweep";

const BLOCKS = 20;
const MAXIMIZE = "store.togglePanelMaximized();";
/**
 * Elements restyled per appended block, on average: the block itself, plus
 * room for an unrelated re-render (a relative time ticking over) during the
 * trace. Before the fix this was about 24 on desktop and 28 on a phone, and
 * grew with the thread.
 */
const BUDGET_PER_BLOCK = 5;

/** Appends `BLOCKS` paragraphs to the last reply, restyling after each, and counts the elements restyled. */
async function restyledPerBlock(page: Page): Promise<number> {
  const cdp = await page.context().newCDPSession(page);
  const events: Array<{ name: string; ph: string; args?: { elementCount?: number } }> = [];
  cdp.on("Tracing.dataCollected", ({ value }) =>
    events.push(...(value as unknown as typeof events)),
  );
  const done = new Promise<void>((resolve) => cdp.once("Tracing.tracingComplete", () => resolve()));
  await cdp.send("Tracing.start", {
    categories: "devtools.timeline",
    transferMode: "ReportEvents",
  });
  await page.evaluate((count) => {
    const items = document.querySelectorAll('[aria-label="Thread stream"] [data-find-item]');
    const reply = items[items.length - 1];
    if (!reply) throw new Error("no reply in the stream");
    for (let i = 0; i < count; i++) {
      const block = document.createElement("p");
      block.textContent = `A streamed paragraph, number ${i}.`;
      reply.appendChild(block);
      void document.body.offsetHeight;
    }
  }, BLOCKS);
  await cdp.send("Tracing.end");
  await done;
  await cdp.detach();
  const restyled = events
    .filter((event) => event.name === "UpdateLayoutTree" && event.ph === "X")
    .reduce((sum, event) => sum + (event.args?.elementCount ?? 0), 0);
  return restyled / BLOCKS;
}

sweepOrSkip("restyle cost of a streamed block", () => {
  let app: SweepApp;

  beforeAll(async () => {
    app = await startSweepApp();
  }, 120_000);

  afterAll(async () => {
    await app?.close();
  });

  const cases = [
    // macOS: the traffic lights' rules are in play.
    { name: "desktop, macOS chrome", viewport: { width: 1440, height: 900 }, chrome: "inset" },
    // Windows and Linux: the window's own controls, with their separator.
    {
      name: "desktop, own window controls",
      viewport: { width: 1440, height: 900 },
      chrome: "controls",
    },
    { name: "phone", viewport: { width: 390, height: 844 }, chrome: null, phone: true },
  ] as const;

  /**
   * The chrome rules read `.q-app[data-sidebar]` and `[data-panel]` where they
   * once asked `.q-app:has(.q-side)` and `:has(.q-rp:not(.q-rp-max > .q-rp))`,
   * and the new-device card reads `[data-panel="maximized"]` where it once
   * asked `.q-pane-host:has(> .q-rp-max)`: the attributes must say the same
   * in every layout.
   */
  it("marks the sidebar and the right panel exactly where they are drawn", async () => {
    const context = await app.browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    const seen: string[] = [];
    for (const path of ["/t/thr_h", "/settings/general", "/pulls"]) {
      await page.goto(`${app.base}${path}?mock=1`);
      // The shell hangs the panel on a thread, and draws its own frame before it
      // has one: steps taken then would all be over by the time it arrives.
      const onThread = path.startsWith("/t/");
      if (onThread) {
        await page.locator('[aria-label="Thread stream"] [data-find-item]').first().waitFor();
      }
      await settle(page, ".q-side, .q-rp, .q-main");
      for (const step of [
        "",
        "store.togglePanel();",
        MAXIMIZE,
        "store.togglePanelMaximized(); store.toggleSidebar();",
        "store.togglePanel();",
      ]) {
        if (step) {
          await inApp(page, step);
          // Asked for alone, so it must come, whether the panel's code is in or not.
          if (onThread && step === MAXIMIZE) {
            await page.locator(".q-pane-host > .q-rp-max").waitFor();
          }
          await settle(page, ".q-side, .q-rp, .q-main");
        }
        const state = await page.evaluate(() => {
          const app = document.querySelector(".q-app");
          return {
            sidebar: app?.getAttribute("data-sidebar") === "open",
            drawnSidebar: document.querySelector(".q-app .q-side") !== null,
            panel: app?.getAttribute("data-panel") === "beside",
            drawnPanel: document.querySelector(".q-app .q-rp:not(.q-rp-max > .q-rp)") !== null,
            maximized: app?.getAttribute("data-panel") === "maximized",
            drawnMaximized: document.querySelector(".q-pane-host > .q-rp-max") !== null,
          };
        });
        seen.push(`${path} ${step || "start"}: ${JSON.stringify(state)}`);
        expect(state.sidebar, `${path} after "${step}": data-sidebar`).toBe(state.drawnSidebar);
        expect(state.panel, `${path} after "${step}": data-panel`).toBe(state.drawnPanel);
        expect(state.maximized, `${path} after "${step}": data-panel maximized`).toBe(
          state.drawnMaximized,
        );
      }
    }
    // The walk saw each state at least once.
    expect(seen.some((line) => line.includes('"drawnPanel":true'))).toBe(true);
    expect(seen.some((line) => line.includes('"drawnSidebar":false'))).toBe(true);
    expect(seen.some((line) => line.includes('"drawnMaximized":true'))).toBe(true);
    await context.close();
  }, 120_000);

  for (const c of cases) {
    it(`restyles only the new block on ${c.name}`, async () => {
      const context = await app.browser.newContext({
        viewport: c.viewport,
        isMobile: "phone" in c,
        hasTouch: "phone" in c,
      });
      const page = await context.newPage();
      await page.goto(`${app.base}/t/thr_h?mock=1`);
      await page.locator('[aria-label="Thread stream"] [data-find-item]').first().waitFor();
      await settle(page, "[data-find-item]");
      await page.evaluate((chrome) => {
        if (!chrome) return;
        document.documentElement.dataset.chrome = chrome;
        if (chrome !== "controls") return;
        // WindowControls renders only inside the desktop shell: stand in for it.
        const controls = document.createElement("div");
        controls.className = "q-winctl";
        controls.innerHTML = '<span class="q-winctl-sep"></span>';
        document.querySelector(".q-app")?.appendChild(controls);
      }, c.chrome);
      await page.waitForTimeout(300);
      const perBlock = await restyledPerBlock(page);
      await context.close();
      expect(perBlock, `${c.name}: elements restyled per appended block`).toBeLessThanOrEqual(
        BUDGET_PER_BLOCK,
      );
    }, 120_000);
  }
});
