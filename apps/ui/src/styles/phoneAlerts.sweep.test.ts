import { afterAll, beforeAll, expect, it } from "vitest";
import { inApp, type SweepApp, settle, startSweepApp, sweepOrSkip } from "@/test/chromiumSweep";

sweepOrSkip("phone alerts", () => {
  let app: SweepApp;
  beforeAll(async () => {
    app = await startSweepApp();
  }, 120_000);
  afterAll(async () => {
    await app?.close();
  });

  it("keeps each account and its meters when changing the saved display preference", async () => {
    const page = await app.browser.newPage({ viewport: { width: 320, height: 700 } });
    try {
      const openLimits = async () => {
        await page.goto(`${app.base}/usage?mock=1`);
        await page.getByRole("radio", { name: "Limits" }).click();
        await page.locator(".q-acct .who").first().waitFor();
      };
      await openLimits();
      const meters = await page.locator(".q-acct .q-meter").count();
      const rows = await page.locator(".q-acct").count();
      expect(meters).toBeGreaterThan(0);
      expect(await page.locator(".q-acct-gh").count()).toBeLessThan(rows);
      expect(await page.getByRole("heading", { name: "Codex", exact: true }).count()).toBe(1);
      await page.goto(`${app.base}/settings/resume?mock=1`);
      const grouping = page.getByRole("switch", { name: "Group accounts by provider" });
      await grouping.click();
      expect(await grouping.getAttribute("aria-checked")).toBe("false");
      await openLimits();
      for (const width of [320, 1280]) {
        await page.setViewportSize({ width, height: 800 });
        await settle(page, ".q-acct");
        expect(await page.locator(".q-acct-gh").count()).toBe(0);
        expect(await page.locator(".q-acct").count()).toBe(rows);
        expect(await page.locator(".q-acct .q-meter").count()).toBe(meters);
        expect(
          await page
            .locator(".q-acct")
            .evaluateAll((all) => all.every((row) => row.scrollWidth <= row.clientWidth)),
        ).toBe(true);
      }
    } finally {
      await page.close();
    }
  }, 90_000);

  it("takes the tap that brings back a tool approval put away", async () => {
    const page = await app.browser.newPage({
      viewport: { width: 390, height: 844 },
      hasTouch: true,
    });
    try {
      await page.goto(`${app.base}/t/thr_a?mock=1`);
      await settle(page, ".q-ph-nav-actions button");
      await inApp(
        page,
        `
        const mcp = await import("/src/features/mcp/inventory.ts");
        mcp.applyMcpEvent({
          type: "mcp_share_approval_requested",
          approval: {
            approval_id: "sweep",
            machine: "atlas",
            server: "github",
            tool: "read_file",
            arguments_preview: "{}",
            requested_at: new Date().toISOString(),
            expires_at: new Date(Date.now() + 600000).toISOString(),
          },
        });
      `,
      );
      const card = page.locator(".q-notice-float > .q-ask-app");
      const notNow = card.getByRole("button", { name: "Not now" });
      await notNow.waitFor({ timeout: 5_000 });
      // A press in the first moment is for what was there before.
      await page.waitForTimeout(700);
      await notNow.click();
      const line = page.locator(".q-notice-float button.q-upd-notes");
      await line.waitFor({ timeout: 5_000 });
      expect(
        await line.evaluate((button) => {
          const box = button.getBoundingClientRect();
          const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
          return hit !== null && button.contains(hit);
        }),
      ).toBe(true);
      // Nothing else in the float lets a press through either.
      expect(
        await page
          .locator(".q-notice-float > *")
          .evaluateAll((cards) => cards.map((each) => getComputedStyle(each).pointerEvents)),
      ).not.toContain("none");
      await line.tap();
      await card.waitFor({ timeout: 5_000 });
    } finally {
      await page.close();
    }
  }, 90_000);

  it("leaves thread actions clear during a reconnect and centres compact toasts", async () => {
    const page = await app.browser.newPage({
      viewport: { width: 390, height: 844 },
      hasTouch: true,
    });
    try {
      await page.goto(`${app.base}/?mock=1`);
      await settle(page, ".q-ph-nav");
      await page.goto(`${app.base}/t/thr_a?mock=1`);
      await settle(page, ".q-ph-nav-actions button");
      await page.locator(".q-ph-device").waitFor({ timeout: 15_000 });
      await inApp(
        page,
        `
        // The mock daemon can deliver a late online event during a resize.
        const keepReconnecting = () => {
          const state = store.getState();
          if (state.connection.status !== "degraded") {
            store.store.setState({...state, connection: {...state.connection, status: "degraded", downSince: Date.now()-30000}});
          }
        };
        store.store.subscribe(keepReconnecting);
        keepReconnecting();
      `,
      );
      await page.locator(".q-ph-connection").waitFor({ timeout: 5_000 });
      expect(await page.locator("[data-sonner-toast]").count()).toBe(0);
      for (const width of [320, 390, 620]) {
        await page.setViewportSize({ width, height: 844 });
        const layout = await page.evaluate(() => {
          const rect = (selector: string) =>
            document.querySelector(selector)?.getBoundingClientRect();
          return {
            controls: rect(".q-ph-nav-actions")?.right,
            alerts: rect(".q-ph-indicators")?.left,
            status: rect(".q-ph-connection")?.right,
          };
        });
        expect(layout.status).toBe(width - 8);
        expect(layout.controls).toBeLessThanOrEqual(layout.alerts ?? 0);
      }
      await page.locator(".q-ph-device").click();
      await page.locator(".q-device-notice").waitFor({ timeout: 5_000 });
      await page.getByRole("button", { name: "Close", exact: true }).first().click();
      await page.setViewportSize({ width: 390, height: 844 });
      await inApp(page, 'store.pushToast({title: "Saved."});');
      const toast = page.locator("[data-sonner-toast]");
      await toast.waitFor({ timeout: 5_000 });
      const bounds = await toast.boundingBox();
      expect(bounds?.width).toBeLessThan(250);
      expect((bounds?.x ?? 0) + (bounds?.width ?? 0) / 2).toBeCloseTo(195, 0);
      await toast.getByRole("button", { name: "Dismiss" }).click();
      await toast.waitFor({ state: "detached", timeout: 5_000 });
      await page.mouse.move(10, 500);
      await inApp(
        page,
        `
        store.pushToast({ title: "A much wider notification behind the other two" });
        store.pushToast({ title: "Ok" });
        store.pushToast({ title: "Go" });
      `,
      );
      const hidden = page.locator(
        '[data-sonner-toast][data-visible="false"][data-mounted="true"] [data-close-button]',
      );
      await hidden.waitFor({ state: "attached", timeout: 5_000 });
      expect(
        await hidden.evaluate((button) => {
          const box = button.getBoundingClientRect();
          const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
          return button.contains(hit);
        }),
      ).toBe(false);
      const behind = page.locator(
        '[data-sonner-toast][data-expanded="false"][data-front="false"] [data-close-button]',
      );
      expect(
        await behind.evaluateAll((buttons) =>
          buttons.map((button) => getComputedStyle(button).pointerEvents),
        ),
      ).toEqual(["none", "none"]);
    } finally {
      await page.close();
    }
  }, 90_000);
});
