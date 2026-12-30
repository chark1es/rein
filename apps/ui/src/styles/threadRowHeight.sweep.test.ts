/**
 * The contents of a thread row out of sight are not laid out: they stand at the
 * height `--q-row-h` gives them, inside the row's own padding (`.q-inbox
 * .q-row` in quiet.css). A wrong height would move the list by the difference
 * each time a row comes into sight, and the sidebar has scroll anchoring off,
 * so nothing would hide it. This renders the real app in Chromium with a list
 * much longer than the window, and compares rows that were never drawn with
 * the same rows drawn.
 *
 * It needs a Chromium (see chromiumSweep.ts); with none it fails in CI and is
 * skipped elsewhere.
 */
import { afterAll, beforeAll, expect, it } from "vitest";

import { inApp, type SweepApp, settle, startSweepApp, sweepOrSkip } from "@/test/chromiumSweep";

sweepOrSkip("the height of a thread row out of sight", () => {
  let app: SweepApp;

  beforeAll(async () => {
    app = await startSweepApp();
  }, 120_000);

  afterAll(async () => {
    await app?.close();
  });

  for (const c of [
    { name: "the sidebar", viewport: { width: 1440, height: 600 }, phone: false },
    { name: "the phone's inbox", viewport: { width: 390, height: 844 }, phone: true },
  ]) {
    it(`is the row's own in ${c.name}`, async () => {
      const context = await app.browser.newContext({
        viewport: c.viewport,
        isMobile: c.phone,
        hasTouch: c.phone,
      });
      const page = await context.newPage();
      await page.goto(`${app.base}/?mock=1`);
      // `settle` alone also takes a list that has not come yet for a still one.
      await page.waitForSelector(".q-inbox [data-thread-id]", { timeout: 30_000 });
      await settle(page, ".q-inbox .q-row");
      await inApp(
        page,
        `const state = store.getState();
         const model = Object.values(state.threads).find((thread) => thread.side_chat_of == null);
         const threads = { ...state.threads };
         for (let index = 0; index < 150; index += 1) {
           const { snoozed_until, settled_override, group, ...rest } = model;
           threads["long_" + index] = {
             ...rest, thread_id: "long_" + index, title: "Long list " + index, pinned: false,
             snoozed_until: null, archived_at: undefined, working: false, active_turn_id: null,
             agent_state: "idle", parent_thread_id: null, section: "active",
             created_at: new Date(Date.UTC(2020, 0, 1, 0, index)).toISOString(),
           };
         }
         store.store.setState({ ...state, threads });`,
      );
      await page.waitForFunction(
        () => document.querySelectorAll('[data-thread-id^="long_"]').length === 150,
      );
      const rows = await page.evaluate(() => {
        const all = [...document.querySelectorAll<HTMLElement>(".q-inbox .q-row")];
        const skipped = all.filter(
          (row) => !row.firstElementChild?.checkVisibility({ contentVisibilityAuto: true }),
        );
        const unseen = skipped.map((row) => row.getBoundingClientRect().height);
        for (const row of skipped) row.style.contentVisibility = "visible";
        return skipped.map((row, index) => ({
          unseen: unseen[index],
          drawn: row.getBoundingClientRect().height,
        }));
      });
      await context.close();
      // Rows that were really skipped, or this compares nothing.
      expect(rows.length).toBeGreaterThan(20);
      for (const row of rows) expect(row.unseen).toBe(row.drawn);
    }, 120_000);
  }
});
