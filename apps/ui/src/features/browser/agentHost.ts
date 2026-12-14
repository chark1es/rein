/**
 * This desktop app hosts agents' browser tabs (ADR-148).
 *
 * Once the Browser tab has been opened in a desktop app whose shell has a
 * browser, the app offers the computer in front its tabs (`browser` `host`)
 * whenever that computer's Labs → Agent browser access is on, again after
 * every reconnect and when another computer comes to the front. Each agent
 * call arrives as a `browser_call` frame and is answered with a `reply`.
 *
 * The rules the app enforces (the daemon enforces its own as well):
 * an agent acts only on a tab it opened, in its own thread; it may not click
 * or type while the person has taken control of the tab; and its tabs keep no
 * cookies or storage.
 */

import type { BrowserCallResult, BrowserOp } from "@/gen";
import type { BrowserCall, ReinClient } from "@/lib/client/client";
import { getClient, getState, onClientChange, setPanelTab } from "@/lib/store/appStore";
import { onAgentSettingChange } from "./agentSetting";
import { browserBridge, capture, closeTab, navigateTab, openTab } from "./controller";
import { type BrowserTab, findTab, getTabs, subscribeTabs } from "./tabs";

/** Longest a page may take to load before the agent hears what it has. */
const LOAD_WAIT_MS = 20_000;
/** Screenshots are scaled down to at most this many pixels across. */
const SHOT_WIDTH = 1280;
const SNAPSHOT_CHARS = 48_000;

let started = false;

/** Starts hosting (once per app); safe to call from every Browser tab mount. */
export function startAgentHost(): void {
  if (started) return;
  if (browserBridge()?.kind !== "native") return;
  started = true;
  let detach: (() => void) | null = null;
  const attach = () => {
    detach?.();
    detach = hostFor(getClient());
  };
  attach();
  onClientChange(attach);
  onAgentSettingChange(attach);
}

/** Hosts for `client` while it is in front; returns the stop. */
function hostFor(client: ReinClient): () => void {
  let live = true;
  const offer = async () => {
    if (!live || !client.browserAgent) return;
    try {
      const answer = await client.request({ type: "browser", request: { type: "get_settings" } });
      const on =
        answer && typeof answer === "object" && "settings" in answer
          ? Boolean((answer as { settings: { agent_access: boolean } }).settings.agent_access)
          : false;
      if (!live) return;
      await client.request({ type: "browser", request: { type: "host", enabled: on } });
    } catch {
      // An older computer, or one that went offline: the next ready tries again.
    }
  };
  const offReady = client.onReady(() => void offer());
  const offCall = client.onBrowserCall((call) => {
    void answer(call).then((result) =>
      client
        .request({ type: "browser", request: { type: "reply", call_id: call.callId, result } })
        .catch(() => undefined),
    );
  });
  void offer();
  return () => {
    live = false;
    offReady();
    offCall();
    if (client.browserAgent) {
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

/** The agent's own tab in its thread, or why it may not use it. */
export function agentTab(
  threadId: string,
  tabId: string,
  { typing }: { typing: boolean },
): BrowserTab | BrowserCallResult {
  const tab = findTab(getTabs(), tabId);
  if (tab?.owner !== "agent" || tab.threadId !== threadId) return err("no_tab");
  if (typing && tab.control === "person") return err("person_has_control");
  return tab;
}

function isResult(value: BrowserTab | BrowserCallResult): value is BrowserCallResult {
  return "result" in value;
}

/** Waits until a tab has finished loading or failed. */
function settled(tabId: string): Promise<BrowserTab | null> {
  return new Promise((resolve) => {
    const check = () => {
      const tab = findTab(getTabs(), tabId);
      if (!tab) return finish(null);
      if (tab.problem || (tab.live && !tab.loading)) return finish(tab);
    };
    let off: (() => void) | null = null;
    const timer = setTimeout(() => finish(findTab(getTabs(), tabId)), LOAD_WAIT_MS);
    function finish(tab: BrowserTab | null) {
      clearTimeout(timer);
      off?.();
      resolve(tab);
    }
    off = subscribeTabs(check);
    queueMicrotask(check);
  });
}

function loadedResult(tab: BrowserTab | null): BrowserCallResult {
  if (!tab) return err("no_tab", "the tab was closed");
  const problem = tab.problem;
  if (problem?.kind === "refused") return err("refused", problem.reason);
  if (problem?.kind === "unreachable")
    return err("unreachable", `${problem.reason}:${problem.port}`);
  if (problem?.kind === "failed") return err("failed", problem.message);
  return ok({ tab: tab.id, url: tab.url, title: tab.title || undefined });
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

/** Does what one call asks, within the rules above. */
export async function answer(call: BrowserCall): Promise<BrowserCallResult> {
  const op: BrowserOp = call.op;
  const bridge = browserBridge();
  if (!bridge) return err("failed", "this app has no browser");
  try {
    switch (op.op) {
      case "open": {
        const opened = openTab(call.threadId, op.url, { owner: "agent" });
        if (!opened.ok) {
          return opened.reason === "full"
            ? err("failed", "the app has as many tabs as it can hold")
            : err("refused", "not an http or https address");
        }
        // The person sees what the agent opened when its thread is in front.
        const route = getState().ui.route;
        if (route.kind === "thread" && route.threadId === call.threadId) setPanelTab("browser");
        return loadedResult(await settled(opened.tabId));
      }
      case "navigate": {
        const tab = agentTab(call.threadId, op.tab, { typing: true });
        if (isResult(tab)) return tab;
        if (!navigateTab(tab.id, op.url)) return err("refused", "not an http or https address");
        return loadedResult(await settled(tab.id));
      }
      case "snapshot": {
        const tab = agentTab(call.threadId, op.tab, { typing: false });
        if (isResult(tab)) return tab;
        const page = (await bridge.call(tab.id, "snapshot", { maxChars: SNAPSHOT_CHARS })) as {
          text?: string;
          url?: string;
          title?: string;
          truncated?: boolean;
          error?: string;
        } | null;
        if (!page || page.error) return err("failed", page?.error ?? "the page did not answer");
        const text = page.truncated
          ? `${page.text ?? ""}\n- (the page goes on)`
          : (page.text ?? "");
        return ok({ tab: tab.id, url: tab.url, title: page.title || undefined, text });
      }
      case "screenshot": {
        const tab = agentTab(call.threadId, op.tab, { typing: false });
        if (isResult(tab)) return tab;
        return await screenshot(tab.id);
      }
      case "click":
      case "type": {
        const tab = agentTab(call.threadId, op.tab, { typing: true });
        if (isResult(tab)) return tab;
        const result = (await bridge.call(
          tab.id,
          op.op,
          op.op === "click"
            ? { ref: op.element }
            : { ref: op.element, text: op.text, submit: op.submit },
        )) as { ok?: boolean; error?: string } | null;
        if (result?.error === "stale") return err("stale_element");
        if (!result?.ok) return err("failed", result?.error ?? "the page did not answer");
        return ok({ tab: tab.id, url: findTab(getTabs(), tab.id)?.url });
      }
      case "close": {
        const tab = agentTab(call.threadId, op.tab, { typing: false });
        if (isResult(tab)) return tab;
        closeTab(tab.id);
        return ok({ tab: tab.id });
      }
    }
  } catch (caught) {
    return err("failed", caught instanceof Error ? caught.message : String(caught));
  }
}
