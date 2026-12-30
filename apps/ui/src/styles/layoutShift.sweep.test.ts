/**
 * Nothing on screen moves by itself (ADR-299). This runs the real app on the
 * mock daemon in Chromium, with classic scrollbars, and checks it two ways:
 *
 * - It walks the main routes at desktop and phone width with every answer
 *   delayed, and fails when Chromium reports a layout shift that moved a
 *   button, a tab, a row or a heading. Screens whose late parts are still being
 *   worked on are in `MAY_STILL_SHIFT`: they are walked and printed, not failed.
 * - It plays the moments that used to move things (a commit running, an
 *   approval arriving, the link dropping, a dialog filling in, a page passing
 *   the fold, a skeleton giving way) and compares positions itself: Chromium
 *   reports no shift for half a second after a click or key, and none ever for
 *   a part that was replaced instead of moved.
 *
 * Chromium only: WebKit (macOS, iOS) reports no layout shifts.
 */

import type { BrowserContext, Page } from "playwright-core";
import { afterAll, beforeAll, expect, it } from "vitest";

import { inApp, type SweepApp, settle, startSweepApp, sweepOrSkip } from "@/test/chromiumSweep";

/** How long each answer of the mock daemon takes: past a skeleton's 180 ms wait. */
const ANSWER_MS = 220;
/** A page is done once nothing was asked for, or shown as loading, for this long. */
const QUIET_MS = 300;
/** The longest a page may take to get there, on a busy machine. */
const DONE_MS = 10_000;
/** Where a walk starts: a page of none of the routes, so each has its first load watched. */
const START = "/pairing";
/**
 * The checks run side by side, on this many pages at once. Each spends most of its
 * time waiting for an answer or for quiet; CI's machine is small.
 */
const PAGES = 3;
/** With its wait for a free page. */
const LONGEST_MS = 180_000;
const DESKTOP = { width: 1280, height: 800 };
const PHONE = { width: 390, height: 844 };

const ROUTES: Record<string, string> = {
  general: "/settings/general",
  appearance: "/settings/appearance",
  notifications: "/settings/notifications",
  shortcuts: "/settings/shortcuts",
  threads: "/settings/threads",
  labs: "/settings/labs",
  access: "/settings/access",
  "threads display": "/settings/chat",
  voice: "/settings/voice",
  worktrees: "/settings/worktrees",
  "source control": "/settings/source-control",
  "auto-resume": "/settings/resume",
  instructions: "/settings/instructions",
  "memory settings": "/settings/memory",
  sync: "/settings/sync",
  secrets: "/settings/secrets",
  account: "/settings/account",
  schedules: "/settings/schedules",
  projects: "/settings/projects",
  forges: "/settings/forges",
  "home draft": "/",
  thread: "/t/thr_a",
  hosts: "/settings/hosts",
  harnesses: "/settings/harnesses",
  "MCP servers": "/library",
  skills: "/library/skills",
  "pull requests": "/pulls",
  issues: "/issues",
  usage: "/usage",
};

/**
 * Routes that may still move something as they load, and why. A shift there is
 * printed, not failed. Take a route off this list once it holds still; never add
 * one to get a change through.
 */
const MAY_STILL_SHIFT: Record<string, string> = {
  thread: "the stream measures its rows as they are drawn",
  harnesses: "the agents found on this computer are listed as they are detected",
  issues: "the list and the detail load with other skeletons",
  usage: "the figures and charts load part by part",
};

/** What a person aims at or reads by its place. */
const HELD = 'button, [role="tab"], [role="switch"], h1, h2, h3, .q-row, .q-field';

type Shift = { what: string; from: string; to: string };

/**
 * Notes every layout shift that moved something in `HELD`, from the first paint on.
 *
 * And every part taken off the screen because something in it began to wait:
 * React hides what a Suspense boundary holds with `display: none !important`, so
 * a page already being read would blink. A lazy part belongs in a boundary of its
 * own, where nothing else goes with it.
 */
async function watchShifts(page: Page): Promise<void> {
  await page.addInitScript((held: string) => {
    const shifts: Shift[] = [];
    (window as unknown as { __shifts: Shift[] }).__shifts = shifts;
    const at = (rect: DOMRectReadOnly) =>
      `${Math.round(rect.x)},${Math.round(rect.y)} ${Math.round(rect.width)}×${Math.round(rect.height)}`;
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries() as unknown as Array<{
        hadRecentInput: boolean;
        sources: Array<{
          node: Node | null;
          previousRect: DOMRectReadOnly;
          currentRect: DOMRectReadOnly;
        }>;
      }>) {
        if (entry.hadRecentInput) continue;
        for (const { node, previousRect, currentRect } of entry.sources) {
          const element = node instanceof Element ? node : (node?.parentElement ?? null);
          const hit = element?.closest(held) ?? element?.querySelector(held);
          if (!element || !hit) continue;
          const words = (hit.getAttribute("aria-label") ?? hit.textContent ?? "").trim();
          shifts.push({
            what: `${element.tagName.toLowerCase()}.${element.classList[0] ?? ""} (${hit.tagName.toLowerCase()} "${words.slice(0, 40)}")`,
            from: at(previousRect),
            to: at(currentRect),
          });
        }
      }
    }).observe({ type: "layout-shift", buffered: true });
    new MutationObserver((changes) => {
      for (const { target } of changes) {
        // A popup that closes is taken away the same way, and is meant to be.
        if (!(target instanceof HTMLElement) || target.closest("[popover]")) continue;
        const { style } = target;
        if (style.display !== "none" || style.getPropertyPriority("display") !== "important") {
          continue;
        }
        shifts.push({
          what: `${target.tagName.toLowerCase()}.${target.classList[0] ?? ""} (hidden while something in it loads)`,
          from: "shown",
          to: "hidden",
        });
      }
    }).observe(document, { subtree: true, attributes: true, attributeFilter: ["style"] });
  }, HELD);
}

/** Every answer from here on arrives late, as over a real link. */
function slowAnswers(page: Page): Promise<void> {
  return inApp(
    page,
    `const client = store.getClient();
    const request = client.request.bind(client);
    const asked = new Map();
    window.__asked = asked;
    let count = 0;
    client.request = async (...args) => {
      const id = ++count;
      asked.set(id, performance.now());
      try {
        return await request(...args);
      } finally {
        await new Promise((resolve) => setTimeout(resolve, ${ANSWER_MS}));
        asked.delete(id);
      }
    };`,
  );
}

/**
 * No answer at all from here on, until `release` below. `answers` are given then
 * for the requests the mock daemon does not know, by their type.
 */
function holdAnswers(page: Page, answers: Record<string, unknown> = {}): Promise<void> {
  return inApp(
    page,
    `const answers = ${JSON.stringify(answers)};
    const client = store.getClient();
    const request = client.request.bind(client);
    const gate = new Promise((open) => { window.__release = open; });
    client.request = async (...args) => {
      await gate;
      return answers[args[0].type] ?? request(...args);
    };`,
  );
}

const release = (page: Page) =>
  page.evaluate(() => (window as unknown as { __release: () => void }).__release());

/** How far down the layout each element starts, whatever an entrance animation does to it. */
function tops(page: Page, selectors: Record<string, string>): Promise<Record<string, number>> {
  return page.evaluate((wanted) => {
    const top = (element: HTMLElement | null): number => {
      let sum = 0;
      for (let at = element; at; at = at.offsetParent as HTMLElement | null) sum += at.offsetTop;
      return element ? sum : -1;
    };
    return Object.fromEntries(
      Object.entries(wanted).map(([name, selector]) => [
        name,
        top(document.querySelector<HTMLElement>(selector)),
      ]),
    );
  }, selectors);
}

/**
 * Waits until the page on screen is done: every answer in, no skeleton left, and
 * quiet for a while, since one answer often asks for the next. False when it did
 * not get there, so a slow machine is never taken for a page that holds still.
 */
function pageDone(page: Page): Promise<boolean> {
  return page.evaluate(
    async ({ quiet, longest }) => {
      const { __asked } = window as unknown as { __asked: Map<number, number> };
      const started = performance.now();
      let since = started;
      while (performance.now() - started < longest) {
        await new Promise((resolve) => setTimeout(resolve, 30));
        const now = performance.now();
        // One that is never answered (a watch) says nothing about the page.
        const waiting = [...__asked.values()].some((at) => now - at < 3_000);
        const loading = [...document.querySelectorAll('[aria-busy="true"]')].some((node) =>
          node.checkVisibility(),
        );
        if (waiting || loading) since = now;
        else if (now - since >= quiet) {
          // The last frame's shifts are reported after it.
          await new Promise((resolve) =>
            requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(resolve, 0))),
          );
          return true;
        }
      }
      return false;
    },
    { quiet: QUIET_MS, longest: DONE_MS },
  );
}

/** Where each visible match stands: its name, left edge, top and width. */
function places(page: Page, selector: string): Promise<string[]> {
  return page.evaluate(
    (wanted) =>
      [...document.querySelectorAll<HTMLElement>(wanted)]
        .filter((node) => node.checkVisibility() && node.getBoundingClientRect().width > 0)
        .map((node) => {
          const rect = node.getBoundingClientRect();
          const name =
            node.getAttribute("aria-label") ??
            (node.matches(".q-git-part") ? "git" : node.matches(".q-th-state") ? "state" : "");
          return `${name || node.className} x=${Math.round(rect.left)} y=${Math.round(rect.top)} w=${Math.round(rect.width)}`;
        }),
    selector,
  );
}

/**
 * The box of each visible match, once none of them changed for `quiet` ms. Fails,
 * naming the selector, when they never held still.
 */
async function boxesHeld(page: Page, selector: string, quiet: number): Promise<string[]> {
  const held = await page.evaluate(
    async ({ wanted, quiet, longest }) => {
      const boxes = () =>
        [...document.querySelectorAll<HTMLElement>(wanted)]
          .filter((node) => node.checkVisibility())
          .map((node) => {
            const { x, y, width, height } = node.getBoundingClientRect();
            return [x, y, width, height].map((edge) => Math.round(edge * 10) / 10).join(" ");
          });
      const started = performance.now();
      let last = boxes();
      let since = started;
      while (performance.now() - since < quiet) {
        if (performance.now() - started > longest) return null;
        await new Promise((resolve) => requestAnimationFrame(resolve));
        const now = boxes();
        if (now.join() !== last.join()) since = performance.now();
        last = now;
      }
      return last;
    },
    { wanted: selector, quiet, longest: DONE_MS },
  );
  if (!held) throw new Error(`never held still: ${selector}`);
  return held;
}

sweepOrSkip("layout shifts", { concurrent: true, timeout: LONGEST_MS }, () => {
  let app: SweepApp;
  beforeAll(async () => {
    app = await startSweepApp({ scrollbars: true });
  }, 120_000);
  afterAll(async () => {
    await app?.close();
  });

  let free = PAGES;
  const waiting: Array<() => void> = [];

  /** Loads `path`, runs `check` on it and closes it, once one of the `PAGES` is free. */
  async function onPage<T>(
    path: string,
    check: (page: Page) => Promise<T>,
    options: { viewport?: typeof DESKTOP; reducedMotion?: "reduce" } = {},
  ): Promise<T> {
    if (free > 0) free -= 1;
    else await new Promise<void>((resolve) => waiting.push(resolve));
    let context: BrowserContext | undefined;
    try {
      context = await app.browser.newContext({ viewport: DESKTOP, ...options });
      const page = await context.newPage();
      await watchShifts(page);
      await page.goto(`${app.base}${path}?mock=1`);
      await settle(page, "button");
      return await check(page);
    } finally {
      // First, or a check that failed would leave the others waiting for good.
      const next = waiting.shift();
      if (next) next();
      else free += 1;
      await context?.close();
    }
  }

  it("holds still while the main routes load, at desktop and phone width", async () => {
    const walk = (label: string, viewport: typeof DESKTOP) =>
      onPage(
        START,
        async (page) => {
          await slowAnswers(page);
          await pageDone(page);
          const found: string[] = [];
          for (const [name, path] of Object.entries(ROUTES)) {
            await page.evaluate(() => {
              (window as unknown as { __shifts: Shift[] }).__shifts.length = 0;
            });
            await inApp(page, `store.navigate(router.parseRoute(${JSON.stringify(path)}));`);
            // Done before the next one starts, so a shift is never put down to the wrong route.
            const done = await pageDone(page);
            const shifts = await page.evaluate(
              () => (window as unknown as { __shifts: Shift[] }).__shifts,
            );
            const lines = shifts.map(
              ({ what, from, to }) => `${label} ${name}: ${what} ${from} → ${to}`,
            );
            if (!done) lines.push(`${label} ${name}: still loading after ${DONE_MS / 1_000} s`);
            const why = MAY_STILL_SHIFT[name];
            if (!why) found.push(...lines);
            else if (lines.length > 0) {
              console.info(`may still shift (${why}):\n  ${[...new Set(lines)].join("\n  ")}`);
            }
          }
          return [...new Set(found)];
        },
        { viewport },
      );
    const [desktop, phone] = await Promise.all([walk("desktop", DESKTOP), walk("phone", PHONE)]);
    expect([...desktop, ...phone]).toEqual([]);
  });

  it("names only routes it walks as ones that may still shift", () => {
    expect(Object.keys(MAY_STILL_SHIFT).filter((name) => !(name in ROUTES))).toEqual([]);
    expect(Object.values(ROUTES)).not.toContain(START);
    // A list that covers everything would check nothing.
    expect(Object.keys(MAY_STILL_SHIFT).length).toBeLessThan(Object.keys(ROUTES).length * 0.6);
  });

  it("keeps the thread header still through a commit and an approval", () =>
    onPage("/t/thr_a", async (page) => {
      const HEADER = ".q-th-head button, .q-th-head .q-th-state, .q-th-head .q-pr-badge";
      await page.locator(".q-git-part.main").waitFor({ timeout: 15_000 });
      const git = (body: string) =>
        inApp(
          page,
          `const actions = await import("/src/features/git-actions/store.ts");
        const thread = store.getState().threads.thr_a;
        const key = actions.gitThreadKey(thread);
        ${body}`,
        );
      const agent = (state: string) =>
        inApp(
          page,
          `const now = store.getState();
        store.store.setState({ ...now, threads: { ...now.threads,
          thr_a: { ...now.threads.thr_a, agent_state: ${JSON.stringify(state)} } } });`,
        );
      // Every label shown, then the state folded to its glyph, then every label folded.
      for (const width of [1600, 1280, 1000]) {
        await page.setViewportSize({ width, height: 800 });
        await agent("thinking");
        await settle(page, HEADER);
        const resting = await places(page, HEADER);
        expect(resting.length).toBeGreaterThan(4);
        // A pull request found late takes its room beside the title and moves no button.
        const FIXED = ".q-th-head button:not(.q-pr-badge), .q-th-head .q-th-state";
        const before = await places(page, FIXED);
        await page.locator(".q-th-lead").evaluate((lead) => {
          const late = document.createElement("span");
          late.id = "late-badge";
          late.style.cssText = "flex: none; width: 90px; height: 24px";
          lead.append(late);
        });
        expect(await places(page, FIXED), `${width} px, a pull request arrives`).toEqual(before);
        await page.locator("#late-badge").evaluate((late) => late.remove());
        const moments: Array<[string, () => Promise<unknown>]> = [
          ["writing the message", () => git('actions.startGitAction(key, "generating_message");')],
          ["committing", () => git('actions.setGitStep(key, "committing");')],
          ["checking the request", () => git('actions.setGitStep(key, "checking_pr");')],
          ["done", () => git("actions.endGitAction(key);")],
          ["reading", () => agent("reading")],
          ["waiting for approval", () => agent("awaiting_approval")],
          ["thinking again", () => agent("thinking")],
        ];
        for (const [moment, play] of moments) {
          await play();
          await page.waitForTimeout(60);
          expect(await places(page, HEADER), `${width} px, ${moment}`).toEqual(resting);
        }
      }
    }));

  // The number comes with a computer's answer, long after the list is drawn (ADR-302).
  for (const { name, viewport, held, stands } of [
    {
      name: "a sidebar with free room",
      viewport: { width: 1280, height: 1000 },
      held: ".q-inbox [data-thread-id], .q-shelf",
      stands: ".q-unreadable-room",
    },
    {
      name: "a full sidebar",
      viewport: { width: 1280, height: 360 },
      held: ".q-inbox [data-thread-id], .q-shelf",
      stands: ".q-unreadable-end",
    },
    {
      name: "the phone's inbox",
      viewport: PHONE,
      held: ".q-inbox [data-thread-id], .q-ph-shelf, .q-ph-fab",
      stands: ".q-ph-fab-gap",
    },
  ]) {
    it(`moves nothing in ${name} when some conversations could not be read`, () =>
      onPage(
        "/",
        async (page) => {
          // The threads themselves: a skeleton has rows too, and no line. Their list
          // names no number, so one that came later would take the line away again.
          await settle(page, ".q-inbox [data-thread-id]");
          await inApp(
            page,
            `for (let tries = 0; tries < 200; tries++) {
              const now = store.getState();
              if (now.connection.status === "online" && now.lastSyncAt !== null && !now.loadingThreads) return;
              await new Promise((resolve) => setTimeout(resolve, 50));
            }
            throw new Error("the list was never read");`,
          );
          await settle(page, held);
          const before = await places(page, held);
          expect(before.length).toBeGreaterThan(1);
          const count = (number: number) =>
            inApp(
              page,
              `store.store.setState({ ...store.getState(), damagedThreads: ${number} });
              await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));`,
            );
          await count(1);
          expect(await page.locator(".q-unreadable").count()).toBe(1);
          expect(await page.locator(`${stands} > .q-unreadable`).count()).toBe(1);
          expect(await places(page, held)).toEqual(before);
          const [line] = await places(page, ".q-unreadable");
          await count(1200);
          expect(await places(page, held)).toEqual(before);
          expect((await places(page, ".q-unreadable"))[0]).toBe(line);
          // Read to the end, where the list would jump down as the line goes.
          const list = page.locator(".q-side-list, .q-ph-body").first();
          await list.evaluate((node) => {
            node.scrollTop = node.scrollHeight;
          });
          const atEnd = await places(page, held);
          await count(0);
          expect(await page.locator(".q-unreadable").count()).toBe(0);
          expect(await places(page, held)).toEqual(atEnd);
          await list.evaluate(async (node) => {
            node.scrollTop = 0;
            await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
          });
          expect(await page.locator(".q-unreadable-end").count()).toBe(0);
          expect(await places(page, held)).toEqual(before);
        },
        { viewport },
      ));
  }

  it("keeps the header and the thread list still when the link drops and returns", () =>
    onPage("/t/thr_a", async (page) => {
      const HELD_HERE = ".q-th-head button, .q-side .q-row, .q-side-search";
      // Connected, with the list and the thread read: what it looks like at rest,
      // and nothing left that would report the link up again by itself.
      await inApp(
        page,
        `for (let tries = 0; tries < 200; tries++) {
        const now = store.getState();
        if (now.connection.status === "online" && now.lastSyncAt !== null && now.logs.thr_a?.loaded) return;
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
      throw new Error("the app never connected");`,
      );
      await settle(page, HELD_HERE);
      const online = await places(page, HELD_HERE);
      // Down for a minute, past the 10 s in which rein only says it is
      // reconnecting (docs/ux.md, section 7). Held until it is let go below: the
      // mock's own client is still up and may say so.
      await inApp(
        page,
        `window.__online = store.getState().connection;
      const down = { ...window.__online, status: "degraded", attempt: 4,
        downSince: Date.now() - 60000 };
      const hold = () => {
        const now = store.getState();
        if (now.connection !== down) store.store.setState({ ...now, connection: down });
      };
      window.__letGo = store.store.subscribe(hold);
      hold();`,
      );
      // The notice is up, and floats.
      await page.locator(".q-notice-float > .q-conn").waitFor({ timeout: 5_000 });
      expect(await places(page, HELD_HERE)).toEqual(online);
      await inApp(
        page,
        `window.__letGo();
      store.store.setState({ ...store.getState(), connection: window.__online });`,
      );
      await page
        .locator(".q-notice-float > .q-conn")
        .waitFor({ state: "detached", timeout: 5_000 });
      expect(await places(page, HELD_HERE)).toEqual(online);
    }));

  // One page for each width; the languages, and the control with and without the
  // mode's name, are taken in turn on it.
  for (const { name, viewport, modes } of [
    { name: "a desktop", viewport: DESKTOP, modes: ["approval_required", "full_access"] },
    // The toolbar row, which shows the glyph alone whatever the mode.
    { name: "a phone", viewport: { width: 320, height: 640 }, modes: ["full_access"] },
  ]) {
    it(`keeps the composer's controls still while a permission mode is on its way, on ${name}`, () =>
      onPage(
        "/t/thr_w",
        async (page) => {
          const phone = viewport.width < 640;
          const TRIGGER = "[data-permission-trigger]";
          const FOOTER = ":is(.q-composer, .q-ph-pill) button";
          const MODES = '[role="menuitemradio"]';
          // A refusal says so in a toast. It floats, but over the control it would
          // take the next case's press.
          await page.addStyleTag({
            content:
              "[data-sonner-toaster], [data-sonner-toaster] * { visibility: hidden !important; pointer-events: none !important }",
          });
          // The computer takes a mode, or holds it until the test refuses it.
          await inApp(
            page,
            `const client = store.getClient();
            const request = client.request.bind(client);
            client.request = (body, ...rest) =>
              body.type === "set_thread_runtime_mode" && window.__hold
                ? new Promise((_, reject) => { window.__refuse = () => reject(new Error("no")); })
                : request(body, ...rest);`,
          );
          const openMenu = async () => {
            await page.locator(TRIGGER).click();
            await page.locator(MODES).nth(2).waitFor({ timeout: 5_000 });
            return boxesHeld(page, MODES, 100);
          };
          const closed = async () => {
            await page.locator(MODES).first().waitFor({ state: "detached", timeout: 5_000 });
            await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
          };
          const controls = async (quiet: number) => {
            const footer = await boxesHeld(page, FOOTER, quiet);
            return { trigger: await boxesHeld(page, TRIGGER, 0), footer };
          };

          for (const locale of ["en", "es", "ja", "zh-CN"]) {
            // As a person does it: the language is changed on another page, and the
            // composer is drawn anew in it.
            await inApp(
              page,
              `store.navigate(router.parseRoute(${JSON.stringify(START)}));
              const i18n = await import("/src/lib/i18n/index.ts");
              await i18n.setLocalePreference(${JSON.stringify(locale)});`,
            );
            await page.locator(TRIGGER).waitFor({ state: "detached", timeout: 15_000 });
            await inApp(page, `store.navigate(router.parseRoute("/t/thr_w"));`);
            await page.locator(TRIGGER).waitFor({ timeout: 15_000 });
            if (phone) {
              // Text that takes two lines puts the controls in a row of their own.
              await page.locator(".q-ph-text textarea").fill("One line\nand another");
              await page.locator(".q-ph-pill[data-expanded]").waitFor({ timeout: 15_000 });
            }
            for (const mode of modes) {
              const where = `${locale}, ${viewport.width} px, ${mode}`;
              const named = await inApp<string>(
                page,
                `window.__hold = false;
                const { modeLabel } = await import("/src/lib/threadControls.ts");
                await store.setThreadRuntimeMode("thr_w", ${JSON.stringify(mode)});
                for (let tries = 0; tries < 100; tries++) {
                  const now = store.getState().threads.thr_w?.runtime_mode ?? "approval_required";
                  if (now === ${JSON.stringify(mode)}) {
                    window.__hold = true;
                    return modeLabel(now);
                  }
                  await new Promise((resolve) => setTimeout(resolve, 50));
                }
                throw new Error("the thread never took the mode");`,
              );
              // Nothing beside the control is still to come.
              const resting = await controls(500);
              const words = await page.locator(TRIGGER).textContent();
              // Or it compares nothing, or another language than it says.
              expect(resting.trigger, where).toHaveLength(1);
              expect(resting.footer.length, where).toBeGreaterThan(2);
              expect(words, where).toBe(mode === "full_access" && !phone ? named : "");
              expect(await page.locator("html").getAttribute("lang"), where).toBe(locale);
              expect(await page.locator(TRIGGER).getAttribute("aria-label"), where).toContain(
                named,
              );

              const rows = await openMenu();
              await page.locator(MODES).nth(2).click();
              await page.locator(`${TRIGGER}[data-pending="plan"]`).waitFor({ timeout: 5_000 });
              await closed();
              expect(await controls(100), `${where}, on its way`).toEqual(resting);
              // The name in force stays, and what tells it apart needs no motion.
              expect(await page.locator(TRIGGER).textContent(), where).toBe(words);
              const signs = await page.locator(TRIGGER).evaluate((node) => ({
                line: getComputedStyle(node).outlineStyle,
                busy: node.querySelector(".q-spin")?.checkVisibility() ?? false,
              }));
              expect(signs, where).toEqual({ line: "dashed", busy: true });

              expect(await openMenu(), `${where}, its menu`).toEqual(rows);
              const asked = await page.locator("[data-asked-mode]").evaluate((node) => ({
                text: node.textContent,
                cut: node.scrollWidth > node.clientWidth,
              }));
              expect(asked.text, where).not.toBe("");
              expect(asked.cut, `${where}, the asked mode's name`).toBe(false);
              await page.keyboard.press("Escape");
              await closed();

              await inApp(page, "window.__refuse();");
              await page.locator(`${TRIGGER}:not([data-pending])`).waitFor({ timeout: 5_000 });
              expect(await controls(100), `${where}, refused`).toEqual(resting);
            }
          }
        },
        { viewport, reducedMotion: "reduce" },
      ));
  }

  it("keeps a dialog's title and buttons in place while it fills in", () =>
    onPage("/t/thr_a", async (page) => {
      await page.getByRole("button", { name: "Thread actions" }).click();
      // More files than the box shows at once.
      const files = (name: string, count: number) => ({
        count,
        paths: Array.from({ length: count }, (_, index) => `src/${name}/file-${index}.ts`),
        truncated: false,
      });
      await holdAnswers(page, {
        git_status: {
          type: "git_status",
          status: {
            branch: "fix/widget",
            upstream: "origin/fix/widget",
            ahead: 1,
            behind: 0,
            staged: files("staged", 3),
            unstaged: files("unstaged", 9),
            untracked: files("untracked", 4),
            operation: null,
            default_branch: "main",
          },
        },
      });
      await page.getByRole("menuitem", { name: /Commit, push and PR/ }).click();
      const status = page.locator('[role="dialog"] .q-git-status');
      await status.locator('[aria-busy="true"]').waitFor({ state: "attached", timeout: 15_000 });
      const PARTS = {
        title: '[role="dialog"] h2',
        message: "#git-commit-message",
        buttons: '[role="dialog"] [data-slot="dialog-footer"]',
      };
      const before = await tops(page, PARTS);
      expect(Math.min(...Object.values(before))).toBeGreaterThan(-1);
      await release(page);
      await status.locator(".q-git-paths").first().waitFor({ timeout: 15_000 });
      expect(await tops(page, PARTS)).toEqual(before);
      // A dialog of another height grows from its top edge, never from its middle.
      await page.locator('[role="dialog"] [data-slot="dialog-body"]').evaluate((body) => {
        const late = document.createElement("div");
        late.style.cssText = "flex: none; height: 180px";
        body.append(late);
      });
      expect((await tops(page, PARTS)).title).toBe(before.title);
    }));

  it("puts the pull requests where their skeleton stood, at phone and desktop width", async () => {
    const visit = (viewport: typeof DESKTOP) =>
      onPage(
        START,
        async (page) => {
          await holdAnswers(page);
          await inApp(page, `store.navigate(router.parseRoute("/pulls"));`);
          const PARTS = {
            filters: ".q-pr-list-head [data-slot=segmented-control-item]",
            tools: ".q-pr-tools",
            rows: ".q-pr-rows",
          };
          await page
            .locator('.q-pr-rows [aria-busy="true"]')
            .waitFor({ state: "attached", timeout: 15_000 });
          const before = await tops(page, PARTS);
          await release(page);
          await page.locator(".q-pr-item").first().waitFor({ timeout: 15_000 });
          const after = await tops(page, PARTS);
          return { before, after };
        },
        { viewport },
      );
    for (const { before, after } of await Promise.all([visit(PHONE), visit(DESKTOP)])) {
      expect(Math.min(...Object.values(before))).toBeGreaterThan(-1);
      expect(after).toEqual(before);
    }
  });

  it("keeps centred content still when a scrollbar comes, and the stream on the composer", () =>
    onPage("/settings/general", async (page) => {
      // With overlay bars there would be nothing to check.
      expect(
        await page.evaluate(() =>
          Number.parseFloat(document.documentElement.style.getPropertyValue("--scrollbar")),
        ),
      ).toBeGreaterThan(0);
      // The page itself: its placeholder is a `.q-form` too, and one replaced between
      // being found and being measured has no box (left 0).
      const left = (height: string) =>
        page.locator(".q-settings .q-form").evaluate((form: HTMLElement, tall) => {
          form.style.boxSizing = "border-box";
          form.style.overflow = "hidden";
          form.style.height = tall;
          const page = form.closest(".q-page") as HTMLElement;
          return {
            left: form.getBoundingClientRect().left,
            fits: page.scrollHeight <= page.clientHeight,
          };
        }, height);
      const short = await left("200px");
      const tall = await left("4000px");
      expect([short.fits, tall.fits]).toEqual([true, false]);
      expect(tall.left).toBe(short.left);

      // The pull request list, under a header outside its scroller, and what every
      // panel and list scrolls in.
      await inApp(page, `store.navigate(router.parseRoute("/pulls"));`);
      await page.locator(".q-pr-item").first().waitFor({ timeout: 15_000 });
      const rows = (height: string) =>
        page.locator(".q-pr-rows").evaluate((list: HTMLElement, tall) => {
          list.style.boxSizing = "border-box";
          list.style.overflow = "hidden";
          list.style.height = tall;
          const scroller = list.closest(".q-scroll") as HTMLElement;
          const { left, width } = list.getBoundingClientRect();
          return { left, width, fits: scroller.scrollHeight <= scroller.clientHeight };
        }, height);
      const few = await rows("100px");
      const many = await rows("4000px");
      expect([few.fits, many.fits]).toEqual([true, false]);
      expect([many.left, many.width]).toEqual([few.left, few.width]);
      const widths = await page.evaluate(() =>
        ["q-scroll", "q-rp-body q-scroll", "q-ph-body", "q-comp-menu-list", "q-diff-files"].map(
          (name) => {
            const box = document.createElement("div");
            box.className = name;
            box.style.cssText = "position: fixed; width: 300px; height: 200px";
            const content = document.createElement("div");
            box.append(content);
            document.body.append(box);
            const at = (height: string) => {
              content.style.height = height;
              return content.getBoundingClientRect().width;
            };
            const found = { name, short: at("10px"), tall: at("900px") };
            box.remove();
            return found;
          },
        ),
      );
      for (const { name, short: before, tall: after } of widths) expect(after, name).toBe(before);

      await inApp(page, `store.navigate(router.parseRoute("/t/thr_a"));`);
      await page.locator(".q-stream .q-vrow").first().waitFor({ timeout: 15_000 });
      // Wide, where the column is capped, and narrow, where its gutters are all it has.
      for (const width of [1600, 960]) {
        await page.setViewportSize({ width, height: 800 });
        await page.waitForTimeout(120);
        const edges = await page.evaluate(() => {
          const box = (selector: string) => {
            const rect = document.querySelector(selector)?.getBoundingClientRect();
            return rect ? [Math.round(rect.left), Math.round(rect.right)] : null;
          };
          return { row: box(".q-stream .q-vrow"), composer: box(".q-dock .q-composer") };
        });
        expect(edges.row, `${width} px`).toEqual(edges.composer);
      }
    }));
});
