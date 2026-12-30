/**
 * Nothing in the thread moves by itself (ADR-295): not when a reply ends, not
 * when the daemon confirms a message, and no two rows overlap while one of
 * them grows. Pixel heights decide all three, so this lays the real app out in
 * Chromium and drives the open thread through the store.
 *
 * It needs a Chromium (see chromiumSweep.ts); with none it fails in CI and is
 * skipped elsewhere.
 */

import type { Page } from "playwright-core";
import { afterAll, beforeAll, expect, it } from "vitest";

import { inApp, type SweepApp, settle, startSweepApp, sweepOrSkip } from "@/test/chromiumSweep";

/** Replaces the open thread's turns and pending rows, and part of its summary. */
const SHOW = `
  const show = (turns, pending, summary) => {
    const state = store.getState();
    store.store.setState({
      ...state,
      threads: { ...state.threads, thr_h: { ...state.threads.thr_h, ...summary } },
      logs: { ...state.logs, thr_h: { ...state.logs.thr_h, turns, pending, loaded: true } },
    });
  };
  const at = new Date().toISOString();
  const said = (itemId, role, text, streaming) =>
    ({ kind: "message", itemId, role, text, attachments: [], streaming });
  const turn = (id, status, items) =>
    ({ id, startedAt: at, status, items, usage: null, changes: null });
  const reply = Array.from({ length: 60 }, (_, index) => "Paragraph " + index + ".").join("\\n\\n");
  const working = { working: true, agent_state: "thinking" };
  const done = { working: false, agent_state: "done", suggested_prompt: undefined };
  // It comes by itself, a moment after the reply: one line, and one that wraps.
  const suggest = (text) => ({ suggested_prompt: { text, turn_id: "sweep_" + text.length } });
  const offered = suggest("Run the terminal tests on Windows too");
  const longOffer = suggest("Add a test that replays an old proof after the nonce rotates, and check that both the desktop and the phone refuse it, then run the whole suite again");
  const running = [turn("sweep_1", "running", [said("ask", "user", "Go on"), said("reply", "assistant", reply, true)])];
  const finished = [turn("sweep_1", "completed", [said("ask", "user", "Go on"), said("reply", "assistant", reply, false)])];
`;

/** Where an element's top is on screen, once the stream has come to rest. */
async function topOf(page: Page, selector: string): Promise<number> {
  await page.waitForTimeout(500);
  const top = await page.evaluate((wanted) => {
    const found = document.querySelectorAll(wanted);
    return found[found.length - 1]?.getBoundingClientRect().top ?? null;
  }, selector);
  if (top === null) throw new Error(`nothing matches ${selector}`);
  return top;
}

sweepOrSkip("the thread holds still", () => {
  let app: SweepApp;

  beforeAll(async () => {
    app = await startSweepApp();
  }, 120_000);

  afterAll(async () => {
    await app?.close();
  });

  const cases = [
    { name: "desktop", viewport: { width: 1440, height: 900 }, phone: false },
    { name: "phone", viewport: { width: 390, height: 844 }, phone: true },
  ];

  async function open(viewport: { width: number; height: number }, phone: boolean): Promise<Page> {
    const context = await app.browser.newContext({ viewport, isMobile: phone, hasTouch: phone });
    const page = await context.newPage();
    await page.goto(`${app.base}/t/thr_h?mock=1`);
    await page.locator('[aria-label="Thread stream"] [data-find-item]').first().waitFor();
    await settle(page, "[data-find-item]");
    return page;
  }

  for (const { name, viewport, phone } of cases) {
    it(`keeps the last words in place when a reply ends on ${name}`, async () => {
      const page = await open(viewport, phone);
      const words = '[data-find-item="reply"] .stream-prose p';
      await inApp(page, `${SHOW} show(running, [], working);`);
      const before = await topOf(page, words);
      const dock = () =>
        page.evaluate(() => document.querySelector(".q-dock")?.getBoundingClientRect().height);
      const height = await dock();
      // The reply ends with the daemon's prediction of the next prompt under it
      // at once, with none, and with one that comes later or is a longer one.
      for (const state of [
        "{ ...done, ...offered }",
        "done",
        "{ ...done, ...offered }",
        "{ ...done, ...longOffer }",
        "done",
      ]) {
        await inApp(page, `${SHOW} show(finished, [], ${state});`);
        const after = await topOf(page, words);
        expect(await page.locator("textarea[data-suggestion]").count(), state).toBe(
          state === "done" ? 0 : 1,
        );
        expect(Math.abs(after - before), state).toBeLessThanOrEqual(0.5);
        expect(await dock(), state).toBe(height);
        // The phone's button floats over the end of the thread, which is empty.
        const covered = await page.evaluate(() => {
          const button = document.querySelector(".q-ph-suggest")?.getBoundingClientRect();
          const receipt = document.querySelector(".q-receipt .q-live-line");
          return button && receipt ? receipt.getBoundingClientRect().bottom - button.top : 0;
        });
        expect(covered, state).toBeLessThanOrEqual(0.5);
      }
      // The end stayed in sight, or this measured nothing.
      expect(await page.locator(".q-stream-jump-btn").count()).toBe(0);
      expect(before).toBeGreaterThan(0);
      expect(before).toBeLessThan(viewport.height);
      await page.context().close();
    }, 120_000);

    it(`keeps a sent message in place when it is confirmed on ${name}`, async () => {
      const page = await open(viewport, phone);
      await inApp(
        page,
        `${SHOW} show(finished, [{ id: "sent", text: "Thanks", attachments: [], at, sending: true }], { ...done, ...offered });`,
      );
      const before = await topOf(page, ".q-bubble");
      await inApp(
        page,
        `${SHOW} show([...finished, turn("sweep_2", "running", [said("sent", "user", "Thanks")])], [], working);`,
      );
      const after = await topOf(page, ".q-bubble");
      expect(Math.abs(after - before)).toBeLessThanOrEqual(0.5);
      await page.context().close();
    }, 120_000);
  }

  it("moves the rows below a growing row in the frame that paints it", async () => {
    const page = await open({ width: 1440, height: 900 }, false);
    await inApp(
      page,
      `${SHOW} show(Array.from({ length: 6 }, (_, index) => turn("row_" + index, "completed", [said("text_" + index, "assistant", "Short.", false)])), [], done);`,
    );
    await topOf(page, ".q-vrow");
    const gap = await page.evaluate(
      () =>
        new Promise<number>((resolve, reject) => {
          const rows = [...document.querySelectorAll<HTMLElement>(".q-vrow")].sort(
            (left, right) => Number(left.dataset.index) - Number(right.dataset.index),
          );
          const [first, second] = rows;
          if (!first || !second) {
            reject(new Error("fewer than two rows"));
            return;
          }
          let reports = 0;
          // Registered after the virtualizer's, so it hears of the size after
          // it, in the same frame and before the paint.
          new ResizeObserver(() => {
            reports += 1;
            if (reports === 1) {
              const block = document.createElement("div");
              block.style.height = "200px";
              first.append(block);
              return;
            }
            resolve(second.getBoundingClientRect().top - first.getBoundingClientRect().bottom);
          }).observe(first);
        }),
    );
    expect(gap).toBeGreaterThanOrEqual(-0.5);
    await page.context().close();
  }, 120_000);
});
