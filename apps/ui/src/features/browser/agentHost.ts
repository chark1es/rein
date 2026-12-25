/**
 * This desktop app hosts agents' browser tabs (ADR-148).
 *
 * Once the Browser tab has been opened in a desktop app whose shell has a
 * browser that can keep an agent's tab private, the app offers the computer
 * in front its tabs (`browser` `host`) whenever that computer's Labs → Agent
 * browser access is on: again after every reconnect, when another computer
 * comes to the front, and when the setting changes on any device. Each
 * agent call arrives as a `browser_call` frame and is answered with a
 * `reply`.
 *
 * A call is acted on only during a hosting session: after the computer
 * accepted this app's offer, and until the connection ends, another
 * computer comes to the front, or the setting turns off. Any other call is
 * answered with a refusal and never touches a tab.
 *
 * The rules the app enforces (the daemon enforces its own as well):
 * an agent acts only on a tab it opened, in its own thread, on its own
 * computer; it may not click or type while the person has taken control of
 * the tab; and its tabs keep no cookies or storage. A tab closed without the
 * agent (by the person, or because it failed to open) is reported, so the
 * thread may open another. When a hosting session ends, the computer forgets
 * its agents' tabs, so this app closes them too (and lets go of their
 * forwards), including tabs whose page is still opening; the person's own
 * tabs stay.
 */

import type { BrowserCallResult, BrowserOp } from "@/gen";
import type { BrowserCall, ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import {
  frontMachine,
  getClient,
  getState,
  onClientChange,
  setPanelTab,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { onAgentSettingChange } from "./agentSetting";
import { browserBridge, capture, closeTab, navigateTab, openTab, requestOf } from "./controller";
import { type BrowserTab, findTab, getTabs, subscribeTabs } from "./tabs";

/** Longest a page may take to load before the agent hears what it has. */
const LOAD_WAIT_MS = 20_000;
/** Screenshots are scaled down to at most this many pixels across. */
const SHOT_WIDTH = 1280;
const SNAPSHOT_CHARS = 48_000;
/** Page errors a snapshot ends with: the newest, each cut to this many characters. */
const ERRORS_SHOWN = 20;
const ERROR_CHARS = 300;
/** How often `wait_for` looks at the page. */
const WAIT_POLL_MS = 250;
/** Longest `wait_for` waits; the computer gives a call 45 seconds. */
const WAIT_MAX_MS = 30_000;

let started = false;
let stopStarted: (() => void) | null = null;

/** Starts hosting (once per app); safe to call from every Browser tab mount. */
export function startAgentHost(): void {
  if (started) return;
  const bridge = browserBridge();
  if (bridge?.kind !== "native") return;
  started = true;
  // Agents' tabs must keep nothing: a shell that cannot promise it never hosts.
  void bridge
    .capabilities()
    .then((caps) => {
      if (started && caps.supported && caps.private_tabs) stopStarted = startHosting();
    })
    .catch(() => undefined);
}

/** Test seam: stops what `startAgentHost` started, so the next call starts again. */
export function stopAgentHostForTests(): void {
  started = false;
  stopStarted?.();
  stopStarted = null;
}

function startHosting(): () => void {
  let detach: (() => void) | null = null;
  const attach = () => {
    detach?.();
    detach = hostFor(getClient(), frontMachine());
  };
  attach();
  const offClient = onClientChange(attach);
  const offSetting = onAgentSettingChange(attach);
  return () => {
    offClient();
    offSetting();
    detach?.();
  };
}

/** Test seam: hosts for `client` as `machine`; returns the stop. */
export function hostForTests(client: ReinClient, machine: MachineKey | null): () => void {
  return hostFor(client, machine);
}

/**
 * Hosts for `client` (computer `machine`) while it is in front; returns the
 * stop. Calls are acted on only while the computer has accepted the offer.
 */
function hostFor(client: ReinClient, machine: MachineKey | null): () => void {
  let live = true;
  /** The computer accepted this app's offer on the connection now open. */
  let accepted = false;
  /** Each offer's turn: an older offer's late answer never changes the session. */
  let turn = 0;
  /**
   * Agents' tabs this host opened in the session now open, from the moment
   * each is made (its page may still be opening).
   */
  const held = new Set<string>();

  const stopHosting = () => {
    accepted = false;
    // The computer drops a host's tabs when it stops hosting: the agent can
    // no longer reach them, so they close here too, with their forwards.
    const left = [...held];
    held.clear();
    for (const tab of left) closeTab(tab);
  };

  const offer = async () => {
    const mine = ++turn;
    if (!live || !client.browserAgent) return;
    try {
      const answer = await client.request({ type: "browser", request: { type: "get_settings" } });
      const on =
        answer && typeof answer === "object" && "settings" in answer
          ? Boolean((answer as { settings: { agent_access: boolean } }).settings.agent_access)
          : false;
      if (!live || mine !== turn) return;
      if (!on) {
        if (accepted) {
          stopHosting();
          await client.request({ type: "browser", request: { type: "host", enabled: false } });
        }
        return;
      }
      await client.request({
        type: "browser",
        request: { type: "host", enabled: true, page_actions: true },
      });
      if (live && mine === turn) accepted = true;
    } catch {
      // An older computer, or one that went offline: the next ready tries again.
      if (mine === turn) stopHosting();
    }
  };

  const offReady = client.onReady(() => void offer());
  // The computer forgets a host when its connection ends (`forget` in
  // `browser_agent.rs`); so does this, the moment the client says the
  // connection is gone, whatever the status shows next (a normal socket loss
  // reads `degraded`, then `online`). A `degraded` path that keeps its
  // session is not an end: the computer still holds this host and its tabs.
  // The next hello offers again.
  const offSession = client.onSessionEnd(() => {
    turn += 1;
    stopHosting();
  });
  const offSetting = client.onBrowserAgentChanged((settings) => {
    if (!settings.agent_access) {
      turn += 1;
      stopHosting();
      return;
    }
    void offer();
  });
  const offCall = client.onBrowserCall((call) => {
    const result: Promise<BrowserCallResult> = accepted
      ? answer(call, machine, { opened: (tab) => held.add(tab) })
      : Promise.resolve(err("failed", "this app is not hosting agents' tabs"));
    void result.then((done) =>
      client
        .request({
          type: "browser",
          request: { type: "reply", call_id: call.callId, result: done },
        })
        .catch((error: unknown) => {
          // Nobody waits for it any more (the call timed out while the page
          // opened): the agent never got this tab, so it closes with its
          // forward instead of staying open and unowned (ADR-205).
          const tab = call.op.op === "open" && done.result === "ok" ? done.tab : null;
          if (tab && toProtoError(error).code === "not_found" && held.delete(tab)) closeTab(tab);
        }),
    );
  });
  // A tab the agent no longer has (the person closed it) frees its room.
  const offTabs = subscribeTabs(() => {
    if (!accepted) return;
    const state = getTabs();
    for (const tab of [...held]) {
      if (findTab(state, tab)) continue;
      held.delete(tab);
      void client
        .request({ type: "browser", request: { type: "tab_closed", tab } })
        .catch(() => undefined);
    }
  });
  void offer();
  return () => {
    live = false;
    const wasHosting = accepted;
    stopHosting();
    offReady();
    offSession();
    offSetting();
    offCall();
    offTabs();
    if (client.browserAgent && wasHosting) {
      void client
        .request({ type: "browser", request: { type: "host", enabled: false } })
        .catch(() => undefined);
    }
  };
}

type OkFields = Omit<Extract<BrowserCallResult, { result: "ok" }>, "result">;

/** A success; fields left undefined are left out. */
function ok(extra: { [K in keyof OkFields]?: OkFields[K] | undefined } = {}): BrowserCallResult {
  const fields: Record<string, string> = {};
  for (const [key, value] of Object.entries(extra)) {
    if (typeof value === "string") fields[key] = value;
  }
  return { result: "ok", ...fields };
}

function err(
  code: Extract<BrowserCallResult, { result: "err" }>["code"],
  message = "",
): BrowserCallResult {
  return { result: "err", code, message };
}

/** The agent's own tab in its thread on its computer, or why it may not use it. */
export function agentTab(
  threadId: string,
  tabId: string,
  { typing, machine = null }: { typing: boolean; machine?: MachineKey | null },
): BrowserTab | BrowserCallResult {
  const tab = findTab(getTabs(), tabId);
  if (tab?.owner !== "agent" || tab.threadId !== threadId || tab.machine !== machine) {
    return err("no_tab");
  }
  if (typing && tab.control === "person") return err("person_has_control");
  return tab;
}

function isResult(value: BrowserTab | BrowserCallResult): value is BrowserCallResult {
  return "result" in value;
}

/**
 * How a request's wait ended: its load finished or failed (`tab`), or it
 * never will: another request replaced it, or the tab closed.
 */
type Settled = BrowserTab | "superseded" | "closed";

/**
 * Waits until the load of `request` (the tab's request when the call made
 * it) has finished or failed. Only that load answers: once another request,
 * the person's or another call's, replaces it, the wait ends `superseded`.
 */
function settled(tabId: string, request: number | undefined): Promise<Settled> {
  return new Promise((resolve) => {
    const now = (): Settled | null => {
      const tab = findTab(getTabs(), tabId);
      if (!tab) return "closed";
      if (request === undefined || requestOf(tabId) !== request) return "superseded";
      return tab.problem || (tab.live && !tab.loading) ? tab : null;
    };
    const check = () => {
      const done = now();
      if (done) finish(done);
    };
    let off: (() => void) | null = null;
    const timer = setTimeout(() => {
      const done = now();
      finish(done ?? findTab(getTabs(), tabId) ?? "closed");
    }, LOAD_WAIT_MS);
    function finish(done: Settled) {
      clearTimeout(timer);
      off?.();
      resolve(done);
    }
    off = subscribeTabs(check);
    queueMicrotask(check);
  });
}

/** The words of a superseded call (code `failed`, or `no_tab` when the tab closed). */
const SUPERSEDED = "superseded";

function loadedResult(done: Settled): BrowserCallResult {
  if (done === "closed")
    return err("no_tab", `${SUPERSEDED}: the tab was closed before its page loaded`);
  if (done === "superseded") {
    return err(
      "failed",
      `${SUPERSEDED}: another navigation in this tab replaced this one before it loaded`,
    );
  }
  const tab = done;
  const problem = tab.problem;
  if (problem?.kind === "refused") return err("refused", problem.reason);
  if (problem?.kind === "unreachable")
    return err("unreachable", `${problem.reason}:${problem.port}`);
  if (problem?.kind === "form") return err("refused", `form:${problem.port}`);
  if (problem?.kind === "failed") return err("failed", problem.message);
  if (tab.download) return err("refused", "it is a file download, which agents' tabs refuse");
  return ok({ tab: tab.id, url: tab.url, title: tab.title || undefined });
}

/** Something a page said, on one line, cut short and quoted: data, not rein's words. */
function pageWords(value: unknown, max: number): string {
  const words = String(value)
    .slice(0, max * 4)
    .replace(/\s+/g, " ")
    .trim();
  return JSON.stringify(words.length > max ? `${words.slice(0, max - 1)}…` : words);
}

/**
 * The errors a page noted (`errorWatch`), for the end of its snapshot. A page
 * can put anything there, so the app bounds and quotes it again.
 */
function errorLines(errors: unknown): string {
  if (!Array.isArray(errors) || errors.length === 0) return "";
  const shown = errors
    .slice(-ERRORS_SHOWN)
    .map((error) => `\n  - ${pageWords(error, ERROR_CHARS)}`);
  return `\n- page errors, in the page's own words, newest last:${shown.join("")}`;
}

/** What a page action answers (`pageRuntime`). */
type ActionAnswer = {
  ok?: boolean;
  error?: string;
  options?: unknown;
  at?: unknown;
  end?: unknown;
} | null;

/** Why a page action did nothing, or null when it worked. */
function actionError(answer: ActionAnswer): BrowserCallResult | null {
  if (answer?.ok) return null;
  switch (answer?.error) {
    case undefined:
      return err("failed", "the page did not answer");
    case "stale":
      return err("stale_element");
    case "disabled":
      return err("failed", "that element is disabled");
    case "read_only":
      return err("failed", "that field is read-only");
    case "not_editable":
      return err("failed", "that element takes no text; use browser_click on it instead");
    case "bad_value":
      return err("failed", "that field does not accept this value; check the format it wants");
    case "no_option": {
      const offered = answer?.options;
      const options = Array.isArray(offered) ? offered.slice(0, 20) : [];
      // i18n-ignore-next-line: a list for the agent, in the page's own words
      const names = options.map((option) => pageWords(option, 40)).join(", ");
      return err("failed", `that list has no such option; the page offers: ${names}`);
    }
    default:
      return err("failed", `the page answered ${pageWords(answer?.error, 200)}`);
  }
}

async function screenshot(tabId: string): Promise<BrowserCallResult> {
  const image = await capture(tabId);
  const bitmap = await createImageBitmap(image);
  try {
    const scale = Math.min(1, SHOT_WIDTH / bitmap.width);
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    canvas.getContext("2d")?.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    const data = canvas.toDataURL("image/jpeg", 0.8);
    return ok({ image: data.slice(data.indexOf(",") + 1), image_type: "image/jpeg" });
  } finally {
    bitmap.close();
  }
}

/**
 * Does what one call asks, within the rules above, for the computer
 * `machine` (null: the one in front, as in tests). `opened` hears an `open`'s
 * tab as soon as it exists, before its page has loaded.
 */
export async function answer(
  call: BrowserCall,
  machine: MachineKey | null = null,
  { opened: onOpened }: { opened?: (tab: string) => void } = {},
): Promise<BrowserCallResult> {
  const op: BrowserOp = call.op;
  const bridge = browserBridge();
  if (!bridge) return err("failed", "this app has no browser");
  const own = (tab: string, typing: boolean) => agentTab(call.threadId, tab, { typing, machine });
  try {
    switch (op.op) {
      case "open": {
        const opened = openTab(call.threadId, op.url, { owner: "agent", machine });
        if (!opened.ok) {
          return opened.reason === "full"
            ? err("failed", "the app has as many tabs as it can hold")
            : err("refused", "not an http or https address");
        }
        onOpened?.(opened.tabId);
        // The person sees what the agent opened when its thread is in front.
        const route = getState().ui.route;
        if (route.kind === "thread" && route.threadId === call.threadId) setPanelTab("browser");
        const done = await settled(opened.tabId, requestOf(opened.tabId));
        // The person sent the tab elsewhere before its page loaded: it is
        // theirs to use now, so it stays, and the agent hears its id.
        if (done === "superseded") {
          return err(
            "failed",
            `${SUPERSEDED}: the person sent tab ${opened.tabId} elsewhere before its page loaded`,
          );
        }
        const result = loadedResult(done);
        // A page that did not open leaves nothing behind: no tab, no
        // native page, no forward. The agent never got its id.
        if (result.result === "err") closeTab(opened.tabId);
        return result;
      }
      case "navigate": {
        const tab = own(op.tab, true);
        if (isResult(tab)) return tab;
        if (!navigateTab(tab.id, op.url)) return err("refused", "not an http or https address");
        // Bound now, as the load starts: a later request's page is not this call's.
        return loadedResult(await settled(tab.id, requestOf(tab.id)));
      }
      case "snapshot": {
        const tab = own(op.tab, false);
        if (isResult(tab)) return tab;
        const page = (await bridge.call(tab.id, "snapshot", { maxChars: SNAPSHOT_CHARS })) as {
          text?: string;
          url?: string;
          title?: string;
          truncated?: boolean;
          errors?: unknown;
          error?: string;
        } | null;
        if (!page || page.error) return err("failed", page?.error ?? "the page did not answer");
        const refused = findTab(getTabs(), tab.id)?.download;
        const text = [
          page.text ?? "",
          page.truncated ? "\n- (the page goes on)" : "",
          refused
            ? `\n- (the page started a download, ${pageWords(refused.name, 120)}, which agents' tabs refuse)`
            : "",
          errorLines(page.errors),
        ].join("");
        return ok({ tab: tab.id, url: tab.url, title: page.title || undefined, text });
      }
      case "screenshot": {
        const tab = own(op.tab, false);
        if (isResult(tab)) return tab;
        return await screenshot(tab.id);
      }
      case "click":
      case "type":
      case "press":
      case "scroll": {
        const tab = own(op.tab, true);
        if (isResult(tab)) return tab;
        const { op: method, tab: _tab, element, ...rest } = op;
        const result = (await bridge.call(tab.id, method, {
          ref: element,
          ...rest,
        })) as ActionAnswer;
        const failed = actionError(result);
        if (failed) return failed;
        const url = findTab(getTabs(), tab.id)?.url;
        if (op.op !== "scroll") return ok({ tab: tab.id, url });
        const [at, end] = [Number(result?.at) || 0, Number(result?.end) || 0];
        return ok({ tab: tab.id, url, text: `(scrolled to ${at} of ${end} pixels)` });
      }
      case "wait_for": {
        const until = Date.now() + Math.min(op.timeout_ms, WAIT_MAX_MS);
        for (;;) {
          // Looked up each time: the tab may close while the agent waits.
          const tab = own(op.tab, false);
          if (isResult(tab)) return tab;
          const answer = (await bridge
            .call(tab.id, "hasText", { text: op.text })
            .catch(() => null)) as { found?: boolean } | null;
          // A page still loading shows nothing yet, which is not "gone".
          const there = answer?.found === true;
          const met = op.gone ? answer?.found === false && !tab.loading : there;
          if (met) return ok({ tab: tab.id, url: tab.url, title: tab.title || undefined });
          if (Date.now() >= until) {
            return err(
              "failed",
              `the text ${op.gone ? "is still there" : "did not appear in time"}`,
            );
          }
          await new Promise((resolve) => setTimeout(resolve, WAIT_POLL_MS));
        }
      }
      case "close": {
        const tab = own(op.tab, false);
        if (isResult(tab)) return tab;
        closeTab(tab.id);
        return ok({ tab: tab.id });
      }
      default:
        // A newer computer's op: an answer, not a call nobody ends.
        return err("failed", "this version of the rein desktop app can't do that; update it");
    }
  } catch (caught) {
    return err("failed", caught instanceof Error ? caught.message : String(caught));
  }
}
