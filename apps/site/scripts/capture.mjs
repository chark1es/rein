/**
 * Capture the real rein UI (mock mode) for the website, in light and dark.
 *
 * Usage:
 *   bun run --cwd apps/ui dev          # in another terminal
 *   node apps/site/scripts/capture.mjs [baseURL]
 *
 * Shots are taken at 2x and encoded as WebP by the same Chromium, so the site
 * ships crisp images without an extra image toolchain. Override the browser
 * with REIN_CHROMIUM; REIN_SHOTS=hero,ide re-captures a subset.
 */
import { mkdir, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const BASE = process.argv[2] ?? "http://127.0.0.1:1420";
const OUT = fileURLToPath(new URL("../public/shots/", import.meta.url));
const EXECUTABLE =
  process.env.REIN_CHROMIUM ??
  `${process.env.HOME}/.cache/ms-playwright/chromium_headless_shell-1255/chrome-headless-shell-linux64/chrome-headless-shell`;

const DESKTOP = { width: 1440, height: 900 };
const PHONE = { width: 390, height: 844 };

const url = (path, theme) => `${BASE}${path}${path.includes("?") ? "&" : "?"}mock=1&theme=${theme}`;

/** @param {import("playwright-core").Page} page @param {string} name */
const openPanelTab = async (page, name) => {
  await page.getByRole("button", { name: "Right panel" }).click();
  const panel = page.getByRole("complementary", { name: "Thread panel" });
  await panel.waitFor({ state: "visible" });
  await panel.getByRole("tab", { name: new RegExp(name) }).click();
  return panel;
};

const expandTree = async (page, path) => {
  const tree = page.getByRole("tree", { name: "Workspace files" });
  await tree.waitFor({ timeout: 10_000 });
  const node = tree.locator(`[data-slot="tree-label"][title="${path}"]`).first();
  if (!(await node.count())) return;
  if ((await node.locator("xpath=..").getAttribute("aria-expanded")) === "false") {
    await node.click();
    await page.waitForTimeout(250);
  }
};

const openTreeFile = async (page, path) => {
  const tree = page.getByRole("tree", { name: "Workspace files" });
  await tree.waitFor({ timeout: 10_000 });
  const node = tree.locator(`[data-slot="tree-label"][title="${path}"]`).first();
  if (
    await node.waitFor({ state: "visible", timeout: 5_000 }).then(
      () => true,
      () => false,
    )
  ) {
    await node.click();
    await page.waitForTimeout(250);
  }
};

const STREAM = '[aria-label="Thread stream"]';

/** @type {Array<{name: string, device: "desktop" | "phone", path: string, wait: string, settle?: number, action?: (page: import("playwright-core").Page) => Promise<void>}>} */
const SHOTS = [
  {
    name: "hero",
    device: "desktop",
    path: "/t/thr_a",
    wait: STREAM,
    action: async (page) => {
      const panel = await openPanelTab(page, "Changes");
      await panel.getByText("tests/setup.ts").first().waitFor({ timeout: 10_000 });
      await page.waitForTimeout(500);
    },
  },
  { name: "thread", device: "desktop", path: "/t/thr_a", wait: STREAM },
  {
    name: "subagents",
    device: "desktop",
    path: "/t/thr_a",
    wait: STREAM,
    action: async (page) => {
      const panel = await openPanelTab(page, "Subagents");
      await panel.getByText("Bisect the auth fixture change on CI").first().waitFor();
      await page.waitForTimeout(400);
    },
  },
  {
    name: "terminal",
    device: "desktop",
    path: "/t/thr_a",
    wait: STREAM,
    action: async (page) => {
      await page.getByRole("button", { name: "Toggle terminal" }).click();
      const panel = page.locator('[aria-label="Terminal panel"]');
      await panel.locator(".xterm-screen").first().waitFor({ state: "visible" });
      await page.waitForTimeout(700);
      await panel.locator(".terminal-surface").click();
      await page.keyboard.type("CI=1 pnpm vitest run --project auth --repeat 3");
      await page.keyboard.press("Enter");
      await page.waitForTimeout(900);
    },
  },
  {
    name: "ide",
    device: "desktop",
    path: "/ide",
    wait: '[aria-label="IDE"]',
    settle: 1600,
    action: async (page) => {
      await expandTree(page, "src");
      await expandTree(page, "src/auth");
      await openTreeFile(page, "src/auth/session.test.ts");
      await expandTree(page, "tests");
      await openTreeFile(page, "tests/setup.ts");
      const tab = page.getByRole("tab", { name: /session\.test\.ts/ }).first();
      if (await tab.count()) await tab.click();
      await page.getByRole("tab", { name: "Diff" }).click();
      await page.getByRole("combobox", { name: /Diff source/ }).click();
      await page.getByRole("option", { name: /^Turn/ }).click();
      await page.waitForTimeout(700);
    },
  },
  {
    name: "limits",
    device: "desktop",
    path: "/usage",
    wait: "text=Tokens per day by harness",
    settle: 600,
    action: async (page) => {
      await page.getByRole("radio", { name: "Limits" }).click();
      await page.getByText("This machine").first().waitFor({ timeout: 10_000 });
      await page.waitForTimeout(400);
    },
  },
  {
    name: "pr",
    device: "desktop",
    path: "/pulls",
    wait: "text=Fix flaky auth test",
    settle: 1200,
    action: async (page) => {
      await page.locator(".q-row").filter({ hasText: "#482" }).first().click();
      await page.getByRole("heading", { name: /Fix flaky auth test/ }).waitFor();
      await page.waitForTimeout(700);
    },
  },
  { name: "mcp", device: "desktop", path: "/library", wait: "text=playwright", settle: 1200 },
  {
    name: "hosts",
    device: "desktop",
    path: "/t/thr_a",
    wait: STREAM,
    action: async (page) => {
      await page.locator(".q-hostbtn").click();
      await page.getByRole("menu", { name: "Hosts" }).waitFor();
      await page.waitForTimeout(350);
    },
  },
  { name: "phone-inbox", device: "phone", path: "/", wait: "text=Fix flaky auth test" },
  { name: "phone-thread", device: "phone", path: "/t/thr_a", wait: STREAM },
  {
    name: "phone-approval",
    device: "phone",
    path: "/t/thr_a",
    wait: STREAM,
    action: async (page) => {
      await page.getByRole("button", { name: "Review" }).click();
      await page.getByRole("dialog").getByRole("button", { name: "Approve" }).waitFor();
      await page.waitForTimeout(500);
    },
  },
];

/** Re-encode a PNG as WebP inside the page, where Chromium has the encoder. */
async function toWebp(page, png) {
  const data = await page.evaluate(async (b64) => {
    const blob = await (await fetch(`data:image/png;base64,${b64}`)).blob();
    const bitmap = await createImageBitmap(blob);
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    canvas.getContext("2d").drawImage(bitmap, 0, 0);
    const out = await canvas.convertToBlob({ type: "image/webp", quality: 0.9 });
    const bytes = new Uint8Array(await out.arrayBuffer());
    let binary = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    }
    return btoa(binary);
  }, png.toString("base64"));
  return Buffer.from(data, "base64");
}

const browser = await chromium.launch({ executablePath: EXECUTABLE, args: ["--no-sandbox"] });
await mkdir(OUT, { recursive: true });
const only = process.env.REIN_SHOTS?.split(",").filter(Boolean);
const selected = only?.length ? SHOTS.filter((shot) => only.includes(shot.name)) : SHOTS;

let failures = 0;
for (const shot of selected) {
  for (const theme of ["light", "dark"]) {
    const context = await browser.newContext({
      viewport: shot.device === "phone" ? PHONE : DESKTOP,
      deviceScaleFactor: 2,
      colorScheme: theme,
    });
    const page = await context.newPage();
    const file = `${OUT}${shot.name}-${theme}.webp`;
    try {
      await page.goto(url(shot.path, theme), { waitUntil: "domcontentloaded" });
      await page.locator(shot.wait).first().waitFor({ timeout: 15_000 });
      await page.waitForTimeout(shot.settle ?? 700);
      if (shot.action) await shot.action(page);
      // Start with the request and answer above the fixed approval controls.
      if (["hero", "thread", "phone-thread", "phone-approval"].includes(shot.name)) {
        await page
          .locator(STREAM)
          .evaluate((stream) => stream.scrollTo({ top: 0, behavior: "instant" }));
        await page.evaluate(() => document.fonts.ready);
        await page.waitForTimeout(200);
      }
      // Toasts are mock-daemon chatter, not part of the product shot.
      await page.addStyleTag({ content: "[data-sonner-toaster]{display:none!important}" });
      const png = await page.screenshot({ animations: "disabled" });
      await writeFile(file, await toWebp(page, png));
      console.log(`ok   ${file}`);
    } catch (error) {
      failures += 1;
      console.error(`FAIL ${file}: ${error instanceof Error ? error.message : error}`);
    } finally {
      await context.close();
    }
  }
}

await browser.close();
if (failures > 0) {
  console.error(`${failures} shot(s) failed`);
  process.exit(1);
}
