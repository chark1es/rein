/**
 * Capture the Quiet native surfaces in mock mode.
 *
 * Usage: node scripts/screenshots.mjs [baseURL]
 *
 * Requires `bun run dev` and a Playwright Chromium in ~/.cache/ms-playwright.
 * Override the binary with REIN_CHROMIUM.
 *
 * The shot list mirrors design/a-quiet-native/shots one for one, plus the
 * surfaces the design shots do not cover (PR list, the change-set card, and
 * the phone PR screens). Desktop screenshots are 1440×900, phone screenshots
 * are 390×844 (plus the 360×780 floor), and every screen is captured in light
 * and dark.
 */
import "./legacy-env.mjs";
import { mkdir } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const BASE = process.argv[2] ?? "http://127.0.0.1:1420";
const OUT = process.env.REIN_SHOTS_OUT
  ? `${process.env.REIN_SHOTS_OUT.replace(/\/$/, "")}/`
  : fileURLToPath(new URL("../screenshots/", import.meta.url));
const EXECUTABLE =
  process.env.REIN_CHROMIUM ??
  `${process.env.HOME}/.cache/ms-playwright/chromium_headless_shell-1248/chrome-headless-shell-linux64/chrome-headless-shell`;

const DESKTOP = { width: 1440, height: 900 };
const PHONE = { width: 390, height: 844 };
/** The narrowest phone we promise to support. */
const PHONE_SMALL = { width: 360, height: 780 };

/** @param {string} path @param {string} theme */
const url = (path, theme) => `${BASE}${path}${path.includes("?") ? "&" : "?"}mock=1&theme=${theme}`;

/** @param {import("playwright-core").Page} page */
const openTerminal = async (page) => {
  await page.getByRole("button", { name: "Toggle terminal" }).click();
  const panel = page.locator('[aria-label="Terminal panel"]');
  await panel.waitFor({ state: "visible" });
  await panel.locator(".xterm-screen").first().waitFor({ state: "visible" });
  // The panel mounts before the attach response; input is dropped until the
  // stream id arrives, so give the mock session a beat to finish opening.
  await page.waitForTimeout(700);
  await panel.locator(".terminal-surface").click();
  await page.keyboard.type("CI=1 pnpm vitest run --project auth --repeat 3");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(900);
};

/** @param {import("playwright-core").Page} page */
const openPanelTab = async (page, name) => {
  await page.getByRole("button", { name: "Right panel" }).click();
  const panel = page.getByRole("complementary", { name: "Thread panel" });
  await panel.waitFor({ state: "visible" });
  await panel.getByRole("tab", { name: new RegExp(name) }).click();
  return panel;
};

/** Switch the Usage page to its Limits view and wait for the accounts. */
const showLimits = async (page) => {
  await page.getByRole("radio", { name: "Limits" }).click();
  await page.locator(".q-acct").first().waitFor({ timeout: 10_000 });
  await page.waitForTimeout(400);
};

/** Expand a directory row in the right panel's file tree. */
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

/** Open a file from the right panel's file tree. */
const openTreeFile = async (page, path) => {
  const tree = page.getByRole("tree", { name: "Workspace files" });
  await tree.waitFor({ timeout: 10_000 });
  const node = tree.locator(`[data-slot="tree-label"][title="${path}"]`).first();
  const appeared = await node
    .waitFor({ state: "visible", timeout: 5_000 })
    .then(() => true)
    .catch(() => false);
  if (appeared) {
    await node.click();
    await page.waitForTimeout(250);
  }
};

/**
 * Each shot lists the design reference it ports. `device` decides the viewport
 * so a desktop screen is never captured at phone width (or the reverse).
 * @type {Array<{
 *   name: string;
 *   device: "desktop" | "phone";
 *   path: string;
 *   wait: string | (() => Promise<void>);
 *   settle?: number;
 *   action?: (page: import("playwright-core").Page) => Promise<void>;
 * }>}
 */
const SHOTS = [
  {
    name: "inbox",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
  },
  {
    // The folding sections open: Working, Snoozed and Settled (ADR-056).
    name: "inbox-sections",
    device: "desktop",
    path: "/t/thr_h",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const sidebar = page.getByRole("navigation", { name: "Threads" });
      for (const name of [/^Working/, /^Snoozed/, /^Settled/]) {
        const heading = sidebar.getByRole("button", { name });
        if ((await heading.count()) > 0) await heading.first().click();
      }
      await page.waitForTimeout(400);
    },
  },
  {
    // Mid-drag (T3's sortable sidebar): an Active thread carried up into
    // Pinned shows the Pin verb, the rows slide aside and the boundary is named.
    name: "thread-drag",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const sidebar = page.getByRole("navigation", { name: "Threads" });
      const rows = sidebar.locator(".q-inbox-active [data-drag-item]");
      await rows.nth(2).waitFor();
      const box = await rows.nth(2).boundingBox();
      const top = await sidebar.locator(".q-inbox").boundingBox();
      if (!box || !top) throw new Error("no rows to drag");
      await page.mouse.move(box.x + 60, box.y + box.height / 2);
      await page.mouse.down();
      // Up to the top edge: with no pins, that pins.
      const steps = 12;
      const from = box.y + box.height / 2;
      const to = top.y + 2;
      for (let step = 1; step <= steps; step += 1) {
        await page.mouse.move(box.x + 60, from + ((to - from) * step) / steps);
      }
      await page.waitForTimeout(400);
    },
  },
  {
    // Settings → Threads, scrolled to its end (Snooze options and Sidebar).
    name: "set-threads",
    device: "desktop",
    path: "/settings/threads",
    wait: "text=Auto-settle",
    action: async (page) => {
      await page.getByRole("heading", { name: "Sidebar" }).last().scrollIntoViewIfNeeded();
      await page.waitForTimeout(300);
    },
  },
  {
    name: "snooze-options",
    device: "desktop",
    path: "/settings/threads",
    wait: "#snooze-options",
    action: async (page) => {
      await page.locator("#snooze-options").scrollIntoViewIfNeeded();
      await page.waitForTimeout(300);
    },
  },
  {
    // A thread's menu with Snooze open: the configured options, then Custom….
    name: "snooze-menu",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const sidebar = page.getByRole("navigation", { name: "Threads" });
      await sidebar.locator(".q-inbox-active [role='option']").nth(1).click({ button: "right" });
      await page.getByRole("menuitem", { name: "Snooze" }).hover();
      await page.waitForTimeout(500);
    },
  },
  {
    name: "custom-snooze",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const sidebar = page.getByRole("navigation", { name: "Threads" });
      await sidebar.locator(".q-inbox-active [role='option']").first().click({ button: "right" });
      await page.getByRole("menuitem", { name: "Snooze" }).hover();
      await page.getByRole("menuitem", { name: "Custom…" }).click();
      await page.getByRole("dialog").waitFor();
      await page.waitForTimeout(400);
    },
  },
  {
    name: "panel-changes",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const panel = await openPanelTab(page, "Changes");
      await panel.getByText("tests/setup.ts").first().waitFor({ timeout: 10_000 });
      await page.waitForTimeout(500);
    },
  },
  {
    name: "subagents",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const panel = await openPanelTab(page, "Subagents");
      await panel
        .getByText("Bisect the auth fixture change on CI")
        .first()
        .waitFor({ timeout: 10_000 });
      await page.waitForTimeout(400);
    },
  },
  {
    name: "terminal",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: openTerminal,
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
      await expandTree(page, "src/db");
      await openTreeFile(page, "src/db/pool.ts");
      const tab = page.getByRole("tab", { name: /session\.test\.ts/ }).first();
      if (await tab.count()) await tab.click();
      // The reference document has an unsaved edit, so the tab shows a dirty
      // dot. Leave a trailing space in the buffer to capture the same state.
      await page.getByRole("tab", { name: "Edit" }).click();
      await page.waitForTimeout(400);
      await page.locator(".q-code .cm-content").first().click();
      await page.keyboard.press("Control+End");
      await page.keyboard.type(" ");
      await page.getByRole("tab", { name: "Diff" }).click();
      await page.getByRole("combobox", { name: /Diff source/ }).click();
      await page.getByRole("option", { name: /^Turn/ }).click();
      await page.waitForTimeout(700);
    },
  },
  {
    name: "ide-switch",
    device: "desktop",
    path: "/ide",
    wait: '[aria-label="IDE"]',
    settle: 1600,
    action: async (page) => {
      const sidebar = page.getByRole("navigation", { name: "Threads" });
      // Open three files in the relay project, leave, and come back: the
      // project keeps its tabs and says so quietly.
      await sidebar.locator('[data-thread-id="thr_b"]').click();
      await page.getByRole("heading", { name: "rein-connect" }).waitFor({ timeout: 10_000 });
      await expandTree(page, "src");
      await expandTree(page, "src/auth");
      await openTreeFile(page, "src/auth/session.test.ts");
      await expandTree(page, "tests");
      await openTreeFile(page, "tests/setup.ts");
      await expandTree(page, "src/db");
      await openTreeFile(page, "src/db/pool.ts");
      await page
        .getByRole("tab", { name: /session\.test\.ts/ })
        .first()
        .click();
      await page.getByRole("tab", { name: /Changes/ }).click();
      await page.getByRole("radio", { name: "vs agent" }).click();
      await sidebar.locator('[data-thread-id="thr_a"]').click();
      await page.getByRole("heading", { name: "api" }).waitFor({ timeout: 10_000 });
      await sidebar.locator('[data-thread-id="thr_b"]').click();
      await page.getByRole("heading", { name: "rein-connect" }).waitFor({ timeout: 10_000 });
      await page.getByText(/Restored \d+ tabs/).waitFor({ timeout: 10_000 });
      await page.getByRole("tab", { name: /Changes/ }).click();
      await page.getByText("tests/setup.ts").first().waitFor({ timeout: 10_000 });
      await page.waitForTimeout(500);
    },
  },
  {
    name: "sidebar-collapsed",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "Hide sidebar" }).click();
      await page.getByRole("button", { name: /Show sidebar/ }).waitFor({ timeout: 10_000 });
      await page.waitForTimeout(400);
    },
  },
  {
    name: "library",
    device: "desktop",
    path: "/library",
    wait: "text=playwright",
    settle: 1200,
  },
  {
    name: "skills",
    device: "desktop",
    path: "/library/skills",
    wait: "text=Installed skills",
    settle: 1200,
  },
  {
    name: "usage",
    device: "desktop",
    path: "/usage",
    wait: "text=Tokens per day by harness",
    settle: 1200,
  },
  {
    // The Activity | Limits switch: how much is left on each account (ADR-064).
    name: "usage-limits",
    device: "desktop",
    path: "/usage",
    wait: "text=Tokens per day by harness",
    settle: 600,
    action: showLimits,
  },
  {
    name: "pr",
    device: "desktop",
    path: "/pulls",
    wait: "text=Fix flaky auth test",
    settle: 1200,
    action: async (page) => {
      await page.locator(".q-row").filter({ hasText: "#482" }).first().click();
      await page.getByRole("heading", { name: /Fix flaky auth test/ }).waitFor({ timeout: 10_000 });
      await page.waitForTimeout(700);
    },
  },
  {
    name: "pr-list",
    device: "desktop",
    path: "/pulls",
    // The sidebar lists a thread with the same title, so wait inside the
    // loaded PR rows rather than for the text anywhere on the page.
    wait: ".q-pr-rows >> text=Fix flaky auth test",
    settle: 1200,
  },
  {
    name: "change-set",
    device: "desktop",
    path: "/t/thr_h",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const card = page.locator(".q-changes").first();
      await card.waitFor({ timeout: 10_000 });
      await card.scrollIntoViewIfNeeded();
      await page.waitForTimeout(600);
    },
  },
  {
    name: "set-hosts",
    device: "desktop",
    path: "/settings/hosts",
    wait: "text=Machines that run agents",
    settle: 1200,
  },
  {
    name: "set-harnesses",
    device: "desktop",
    path: "/settings/harnesses",
    wait: "text=CLI versions",
    settle: 1200,
    action: async (page) => {
      await page.getByRole("button", { name: "Codex: Update available, view details" }).click();
      await page.getByRole("button", { name: "Update now" }).click();
      await page.keyboard.press("Escape");
      await page
        .getByRole("button", { name: "View the Codex update log" })
        .click({ timeout: 10_000 });
      await page.getByText("added 1 package in 4s").waitFor({ timeout: 5_000 });
      // The log dialog fades in; let it finish so the shot shows the log.
      await page.waitForTimeout(400);
    },
  },
  {
    name: "set-about",
    device: "desktop",
    path: "/settings/general?appupdate=1",
    wait: "text=Restart to update",
    settle: 1200,
  },
  {
    name: "update-downloading",
    device: "desktop",
    path: "/t/thr_a?appupdate=1",
    wait: "text=Downloading update",
    settle: 300,
  },
  {
    name: "update-ready",
    device: "desktop",
    path: "/t/thr_a?appupdate=1",
    wait: "text=Restart to update",
    settle: 600,
  },
  {
    name: "hosts-menu",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.locator(".q-hostbtn").click();
      await page.getByRole("menu", { name: "Hosts" }).waitFor();
      await page.waitForTimeout(350);
    },
  },
  {
    name: "set-devices",
    device: "desktop",
    path: "/settings/devices",
    wait: "text=Pair through relay",
    settle: 1200,
  },
  {
    name: "set-providers",
    device: "desktop",
    path: "/settings/providers",
    wait: "text=CLIProxyAPI on atlas",
    settle: 1200,
  },
  {
    name: "palette",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.keyboard.press("Control+k");
      await page.getByRole("dialog").waitFor({ state: "visible" });
      await page.waitForTimeout(350);
    },
  },
  {
    name: "state-empty",
    device: "desktop",
    path: "/?scenario=empty",
    wait: "text=Start a thread",
    settle: 500,
  },
  {
    name: "state-loading",
    device: "desktop",
    path: "/t/thr_a?scenario=loading",
    wait: '[aria-label="Loading thread"]',
    // The mock opens the handshake, publishes cached hosts, then holds lists.
    settle: 1800,
  },
  {
    name: "state-offline",
    device: "desktop",
    path: "/t/thr_a?scenario=offline",
    wait: "text=atlas is unreachable from this device",
    settle: 500,
  },
  {
    name: "state-error",
    device: "desktop",
    path: "/t/thr_e?scenario=error",
    wait: "text=This thread couldn’t be loaded",
    // The list reload fails after the simulated relay drop (~1.2 s), which is
    // when the sidebar banner appears. The reference also shows the hosts
    // popover open from the footer trigger.
    settle: 2200,
    action: async (page) => {
      await page.locator(".q-hostbtn").click();
      await page.getByRole("menu", { name: "Hosts" }).waitFor();
      await page.waitForTimeout(350);
    },
  },
  {
    name: "p-inbox",
    device: "phone",
    path: "/",
    wait: "text=Fix flaky auth test",
  },
  {
    name: "p-inbox-sections",
    device: "phone",
    path: "/",
    wait: "text=Fix flaky auth test",
    action: async (page) => {
      for (const name of [/^Working/, /^Snoozed/, /^Settled/]) {
        const heading = page.getByRole("button", { name });
        if ((await heading.count()) > 0) await heading.first().click();
      }
      await page.waitForTimeout(400);
    },
  },
  {
    // Phone: a thread's menu (Move up, Move down and Arrange threads…).
    name: "p-thread-menu",
    device: "phone",
    path: "/",
    wait: "text=Fix flaky auth test",
    action: async (page) => {
      await page.locator(".q-inbox-active [role='option']").first().click({ button: "right" });
      await page.getByRole("menu").first().waitFor();
      await page.waitForTimeout(500);
    },
  },
  {
    // Phone: Arrange threads, opened from a thread's menu.
    name: "p-arrange",
    device: "phone",
    path: "/",
    wait: "text=Fix flaky auth test",
    action: async (page) => {
      await page.locator(".q-inbox-active [role='option']").first().click({ button: "right" });
      await page.getByRole("menuitem", { name: "Arrange threads…" }).click();
      await page.locator(".q-arrange").waitFor();
      await page.waitForTimeout(600);
    },
  },
  {
    // Mid-drag in the sheet: the card under the finger names the drop.
    name: "p-arrange-drag",
    device: "phone",
    path: "/",
    wait: "text=Fix flaky auth test",
    action: async (page) => {
      await page.locator(".q-inbox-active [role='option']").first().click({ button: "right" });
      await page.getByRole("menuitem", { name: "Arrange threads…" }).click();
      await page.locator(".q-arrange").waitFor();
      await page.waitForTimeout(600);
      const handles = page.locator(".q-arrange-handle");
      const box = await handles.nth(3).boundingBox();
      const list = await page.locator(".q-arrange").boundingBox();
      if (!box || !list) throw new Error("no handle to drag");
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await page.mouse.down();
      // Onto the Pinned header: the card says Pin and the header takes the accent.
      const from = box.y + box.height / 2;
      const to = list.y + 16;
      for (let step = 1; step <= 10; step += 1) {
        await page.mouse.move(box.x + box.width / 2, from + ((to - from) * step) / 10);
      }
      await page.waitForTimeout(400);
    },
  },
  {
    name: "p-thread",
    device: "phone",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
  },
  {
    name: "p-changes",
    device: "phone",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "Changes and subagents" }).click();
      const sheet = page.getByRole("dialog", { name: "Thread panel" });
      await sheet.getByText("tests/setup.ts").first().waitFor({ timeout: 10_000 });
      await page.waitForTimeout(500);
    },
  },
  {
    name: "p-pr-list",
    device: "phone",
    path: "/pulls",
    wait: ".q-pr-rows >> text=Fix flaky auth test",
    settle: 1000,
  },
  {
    name: "p-pr",
    device: "phone",
    path: "/pulls",
    wait: "text=Fix flaky auth test",
    settle: 1000,
    action: async (page) => {
      await page.locator(".q-row").filter({ hasText: "#482" }).first().click();
      await page.getByRole("heading", { name: /Fix flaky auth test/ }).waitFor({ timeout: 10_000 });
      await page.waitForTimeout(700);
    },
  },
  {
    name: "p-change-set",
    device: "phone",
    path: "/t/thr_h",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      const card = page.locator(".q-changes").first();
      await card.waitFor({ timeout: 10_000 });
      await card.scrollIntoViewIfNeeded();
      await page.waitForTimeout(600);
    },
  },
  {
    name: "p-subagents",
    device: "phone",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "Changes and subagents" }).click();
      const sheet = page.getByRole("dialog", { name: "Thread panel" });
      await sheet.getByRole("tab", { name: /Subagents/ }).click();
      await sheet
        .getByText("Bisect the auth fixture change on CI")
        .first()
        .waitFor({ timeout: 10_000 });
      await page.waitForTimeout(400);
    },
  },
  {
    name: "p-approval",
    device: "phone",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "Review" }).click();
      await page.getByRole("dialog").getByRole("button", { name: "Approve" }).waitFor();
      await page.waitForTimeout(450);
    },
  },
  {
    name: "p-terminal",
    device: "phone",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: openTerminal,
  },
  {
    name: "p-pairing",
    device: "phone",
    path: "/pairing",
    wait: "text=Pair with orion",
    settle: 500,
  },
  {
    name: "p-usage",
    device: "phone",
    path: "/usage",
    wait: "text=Auto-resumes at",
    settle: 1200,
  },
  {
    name: "p-usage-limits",
    device: "phone",
    path: "/usage",
    wait: "text=Auto-resumes at",
    settle: 600,
    action: showLimits,
  },
  {
    name: "p-mcp",
    device: "phone",
    path: "/library",
    wait: "text=playwright",
    settle: 1000,
  },
  {
    name: "p-skills",
    device: "phone",
    path: "/library/skills",
    wait: "text=Installed skills",
    settle: 1000,
  },
];

/** Raise a toast through the dev server's own store module (mock mode only). */
const raiseToast = async (page, input) => {
  await page.evaluate(async (toast) => {
    const store = await import("/src/lib/store/appStore.ts");
    store.pushToast(toast);
  }, input);
  await page.waitForTimeout(450);
};

/** Surfaces the UI audit adds on top of the design shots (`REIN_AUDIT=1`). */
const AUDIT_SHOTS = [
  {
    name: "a-new-thread",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "New thread", exact: true }).first().click();
      await page.getByRole("dialog").waitFor({ state: "visible" });
      await page.waitForTimeout(400);
    },
  },
  {
    name: "a-shortcuts",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.keyboard.press("ControlOrMeta+/");
      await page.getByRole("dialog").waitFor({ state: "visible" });
      await page.waitForTimeout(400);
    },
  },
  {
    name: "a-thread-actions",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "Thread actions" }).click();
      await page.getByRole("menu").first().waitFor({ state: "visible" });
      await page.waitForTimeout(350);
    },
  },
  {
    name: "a-row-actions",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page
        .getByRole("button", { name: "Actions for Migrate session store to Redis" })
        .click();
      await page.getByRole("menu").first().waitFor({ state: "visible" });
      await page.waitForTimeout(350);
    },
  },
  {
    name: "a-model-select",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      // The composer's model chip opens the thread settings; show the model suggestions in it.
      await page.locator("button.q-model").first().click();
      const settings = page.getByRole("dialog", { name: "Thread settings" });
      await settings.waitFor({ state: "visible" });
      await settings.getByRole("button", { name: "Show suggestions" }).click();
      await page.getByRole("listbox").first().waitFor({ state: "visible" });
      await page.waitForTimeout(450);
    },
  },
  {
    name: "a-tooltip",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "Right panel" }).hover();
      await page.getByRole("tooltip").waitFor({ state: "visible" });
      await page.waitForTimeout(250);
    },
  },
  {
    name: "a-toasts",
    device: "desktop",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await raiseToast(page, { variant: "success", title: "Delegated to codex." });
      await raiseToast(page, {
        variant: "error",
        title: "Couldn't send the reply to atlas.",
        description: "The relay closed the stream. Your draft is still in the composer.",
      });
    },
  },
  {
    name: "a-settings-appearance",
    device: "desktop",
    path: "/settings/appearance",
    wait: 'main[aria-label="Settings"]',
    settle: 1200,
  },
  {
    name: "a-add-mcp",
    device: "desktop",
    path: "/library",
    wait: "text=playwright",
    settle: 1200,
    action: async (page) => {
      await page.getByRole("button", { name: "Add MCP server" }).first().click();
      await page.getByRole("dialog").waitFor({ state: "visible" });
      await page.waitForTimeout(400);
    },
  },
  {
    name: "a-settings-autoresume",
    device: "desktop",
    path: "/settings/resume",
    wait: 'main[aria-label="Settings"]',
    settle: 1200,
  },
  {
    name: "a-settings-forges",
    device: "desktop",
    path: "/settings/forges",
    wait: "text=Forges",
    settle: 1200,
  },
  {
    name: "a-settings-account",
    device: "desktop",
    path: "/settings/account",
    wait: "text=Account",
    settle: 1200,
  },
  {
    name: "a-p-new-thread",
    device: "phone",
    path: "/",
    wait: "text=Fix flaky auth test",
    action: async (page) => {
      await page.getByRole("button", { name: "New thread" }).first().click();
      await page.getByRole("dialog").waitFor({ state: "visible" });
      await page.waitForTimeout(450);
    },
  },
  {
    name: "a-p-thread-actions",
    device: "phone",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await page.getByRole("button", { name: "Thread actions" }).click();
      await page.getByRole("menu").first().waitFor({ state: "visible" });
      await page.waitForTimeout(350);
    },
  },
  {
    name: "a-p-settings",
    device: "phone",
    path: "/settings/appearance",
    wait: "main",
    settle: 1200,
  },
  {
    name: "a-p-toasts",
    device: "phone",
    path: "/t/thr_a",
    wait: '[aria-label="Thread stream"]',
    action: async (page) => {
      await raiseToast(page, {
        variant: "error",
        title: "Couldn't send the reply to atlas.",
        description: "The relay closed the stream. Your draft is still in the composer.",
      });
    },
  },
];

if (process.env.REIN_AUDIT === "1") SHOTS.push(...AUDIT_SHOTS);

const browser = await chromium.launch({ executablePath: EXECUTABLE, args: ["--no-sandbox"] });
await mkdir(OUT, { recursive: true });

// REIN_SHOTS=inbox,ide re-captures a subset while iterating on one screen.
const only = process.env.REIN_SHOTS?.split(",")
  .map((name) => name.trim())
  .filter(Boolean);
const selected = only?.length ? SHOTS.filter((shot) => only.includes(shot.name)) : SHOTS;

let failures = 0;
for (const shot of selected) {
  // REIN_PHONE_FLOOR=0 skips the 360 px floor (the audit only needs 390).
  const phones = process.env.REIN_PHONE_FLOOR === "0" ? [PHONE] : [PHONE, PHONE_SMALL];
  const sizes = shot.device === "phone" ? phones : [DESKTOP];
  for (const size of sizes) {
    const sizeName = String(size.width);
    for (const theme of ["light", "dark"]) {
      const context = await browser.newContext({
        viewport: size,
        deviceScaleFactor: 1,
        colorScheme: theme,
      });
      const page = await context.newPage();
      const file = `${OUT}${shot.name}-${sizeName}-${theme}.png`;
      try {
        await page.goto(url(shot.path, theme), { waitUntil: "domcontentloaded" });
        if (typeof shot.wait === "string") {
          await page.locator(shot.wait).first().waitFor({ timeout: 15_000 });
        } else {
          await shot.wait();
        }
        await page.waitForTimeout(shot.settle ?? 700);
        if (shot.action) await shot.action(page);
        await page.screenshot({ path: file, animations: "disabled" });
        console.log(`ok  ${file}`);
      } catch (error) {
        failures += 1;
        console.error(`FAIL ${file}: ${error instanceof Error ? error.message : error}`);
        await page.screenshot({ path: file, animations: "disabled" }).catch(() => undefined);
      } finally {
        await context.close();
      }
    }
  }
}

await browser.close();
if (failures > 0) {
  console.error(`${failures} screenshot(s) failed`);
  process.exit(1);
}
