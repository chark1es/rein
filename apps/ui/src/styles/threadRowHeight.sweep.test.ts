/**
 * A thread row out of sight is not laid out: it stands at the height
 * `--q-row-h` gives it (`.q-inbox .q-row` in quiet.css). A wrong height would
 * move the list by the difference each time a row comes into sight, and the
 * sidebar has scroll anchoring off, so nothing would hide it. This renders
 * the real app in Chromium and compares the two.
 *
 * It needs a Chromium (see chromiumSweep.ts); with none it fails in CI and is
 * skipped elsewhere.
 */
import { afterAll, beforeAll, expect, it } from "vitest";

import { type SweepApp, settle, startSweepApp, sweepOrSkip } from "@/test/chromiumSweep";

sweepOrSkip("the height of a thread row out of sight", () => {
  let app: SweepApp;

  beforeAll(async () => {
    app = await startSweepApp();
  }, 120_000);

  afterAll(async () => {
    await app?.close();
  });

  for (const c of [
    { name: "the sidebar", viewport: { width: 1440, height: 900 }, phone: false },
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
      await settle(page, ".q-inbox .q-row");
      const rows = await page.evaluate(() =>
        [...document.querySelectorAll<HTMLElement>(".q-inbox .q-row")].map((row) => {
          const style = getComputedStyle(row);
          const given = style.getPropertyValue("--q-row-h").trim();
          const skips = style.contentVisibility;
          // Laid out for real, whether or not it is in sight.
          row.style.contentVisibility = "visible";
          return { given, skips, own: `${row.getBoundingClientRect().height}px` };
        }),
      );
      await context.close();
      expect(rows.length).toBeGreaterThan(0);
      for (const row of rows) expect(row).toEqual({ given: row.own, skips: "auto", own: row.own });
    }, 120_000);
  }
});
