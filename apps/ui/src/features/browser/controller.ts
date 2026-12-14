/**
 * What the browser's tabs do (ADR-148): open, navigate, place and close the
 * shell's pages, follow what they load, pick elements and capture them.
 *
 * A thread's `localhost` means the thread's computer. On that computer the
 * tab loads it directly; from another computer it loads through a local
 * forward of the preview tunnel (ADR-158), only for a port the thread's
 * server list names, and the address bar keeps showing `localhost:<port>`.
 */

import { threadTrayKey } from "@/features/attachments/persistence";
import { addAttachmentFiles, requestAnnotate } from "@/features/attachments/use-attachments";
import { planFor, serverPreview, showForwardedPage } from "@/features/servers/openServer";
import { holdServers, latestServers, serversStatus } from "@/features/servers/serversStore";
import type { LocalServersView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { appendToComposer, getClient, getState } from "@/lib/store/appStore";
import { type Forwarded, loadUrl, loopbackPort, normaliseAddress, shownUrl } from "./address";
import {
  type BrowserBridge,
  nativeBrowserBridge,
  refusalCode,
  type TabEvent,
  type TabLayout,
} from "./bridge";
import { demoBrowserBridge } from "./demoBridge";
import {
  captureName,
  cropImage,
  cropRect,
  type PickedElement,
  pickedText,
  readPicked,
} from "./pick";
import {
  addTab,
  findTab,
  frontTab,
  getTabs,
  newTabId,
  patchTab,
  removeTab,
  setTabs,
  type TabOwner,
  type TabProblem,
} from "./tabs";
import { placePage, type Rect, type Viewport } from "./viewport";

let cached: BrowserBridge | null | undefined;

/** The bridge for this app: the desktop shell's, demo mode's, or none. */
export function browserBridge(client: ReinClient = getClient()): BrowserBridge | null {
  if (cached !== undefined) return cached;
  cached = nativeBrowserBridge() ?? (client.isMock ? demoBrowserBridge() : null);
  if (cached) start(cached);
  return cached;
}

/** Test seam: use `bridge` from now on (null for none). */
export function setBrowserBridgeForTests(bridge: BrowserBridge | null | undefined): void {
  stopListening?.();
  stopListening = null;
  cached = bridge;
  releases.clear();
  placements.clear();
  if (bridge) start(bridge);
}

let stopListening: (() => void) | null = null;

function start(bridge: BrowserBridge): void {
  // A page left by an earlier load of the view (a reload, an interface
  // update) is closed: nothing here knows about it any more.
  void bridge.closeAll().catch(() => undefined);
  stopListening = bridge.listen(onShellEvent);
}

/** Each tab's forward use (ADR-158), released when the tab stops showing it. */
const releases = new Map<string, () => void>();
/** Each tab's last placement, kept while it is hidden. */
const placements = new Map<string, TabLayout>();

function release(tabId: string): void {
  releases.get(tabId)?.();
  releases.delete(tabId);
}

type Target = { load: string; shown: string; forwarded: Forwarded | null };

class Unreachable extends Error {
  constructor(readonly problem: TabProblem) {
    super(problem.kind);
  }
}

/** The thread's server list, waiting a few seconds for a first answer. */
function serversView(client: ReinClient, threadId: string): Promise<LocalServersView | null> {
  const known = latestServers(client, threadId);
  if (known) return Promise.resolve(known);
  return new Promise((resolve) => {
    let done = false;
    let letGo: (() => void) | null = null;
    const finish = (view: LocalServersView | null) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      queueMicrotask(() => letGo?.());
      resolve(view);
    };
    const timer = setTimeout(() => finish(null), 6000);
    letGo = holdServers(client, threadId, (view) => finish(view));
    if (done) queueMicrotask(() => letGo?.());
  });
}

/** Where `shown` loads for a tab of `threadId`, opening a forward when needed. */
async function target(threadId: string, shown: string, tabId: string): Promise<Target> {
  const port = loopbackPort(shown);
  const client = getClient();
  if (port === null || client.isMock || client.sameComputer) {
    return { load: shown, shown, forwarded: null };
  }
  const view = await serversView(client, threadId);
  if (!view) {
    const status = serversStatus(client, threadId);
    if (status.status === "error" && status.error) {
      throw new Unreachable({ kind: "failed", message: errorWords(status.error).message });
    }
    throw new Unreachable({ kind: "unreachable", reason: "noList", port });
  }
  const plan = planFor(client, view);
  if (plan.kind === "blocked") {
    throw new Unreachable({ kind: "unreachable", reason: plan.reason, port });
  }
  if (!view.servers.some((server) => server.port === port)) {
    throw new Unreachable({ kind: "unreachable", reason: "notListed", port });
  }
  const preview = await serverPreview(client, threadId, { port }, plan);
  const forwarded: Forwarded = { port, origin: new URL(preview.url).origin };
  // The tab shows the page: the forward stays while it does.
  const previous = releases.get(tabId);
  releases.set(tabId, showForwardedPage(client, threadId, port));
  previous?.();
  return { load: loadUrl(shown, forwarded), shown, forwarded };
}

function problemOf(caught: unknown): TabProblem {
  if (caught instanceof Unreachable) return caught.problem;
  const code = refusalCode(caught);
  if (code === "scheme" || code === "app_origin" || code === "invalid") {
    return { kind: "refused", reason: code };
  }
  const words = errorWords(toProtoError(caught));
  return { kind: "failed", message: words.hint ? `${words.message} ${words.hint}` : words.message };
}

const HIDDEN: TabLayout = { x: 0, y: 0, width: 1, height: 1, zoom: 1, visible: false };

/** Loads `shown` in a tab, opening its page in the shell the first time. */
async function load(tabId: string, shown: string): Promise<void> {
  const bridge = browserBridge();
  const tab = findTab(getTabs(), tabId);
  if (!bridge || !tab) return;
  setTabs((state) => patchTab(state, tabId, { url: shown, loading: true, problem: null }));
  try {
    const next = await target(tab.threadId, shown, tabId);
    // Closed or moved on while the forward opened.
    const current = findTab(getTabs(), tabId);
    if (!current || current.url !== shown) return;
    if (!next.forwarded) release(tabId);
    // Before the page loads: the shell's first load event can arrive before
    // its open answers, and it must already read as the server's address.
    setTabs((state) => patchTab(state, tabId, { forwarded: next.forwarded }));
    if (current.live) {
      await bridge.navigate(tabId, next.load);
    } else {
      await bridge.open(
        tabId,
        next.load,
        current.owner === "agent",
        placements.get(tabId) ?? HIDDEN,
      );
    }
    setTabs((state) => patchTab(state, tabId, { live: true }));
    if (!current.live) relayout();
  } catch (caught) {
    setTabs((state) => patchTab(state, tabId, { loading: false, problem: problemOf(caught) }));
  }
}

export type OpenResult = { ok: true; tabId: string } | { ok: false; reason: "address" | "full" };

/** Opens a tab for `threadId` on `address` (what the person typed or an agent asked for). */
export function openTab(
  threadId: string,
  address: string,
  { owner = "person", front = true }: { owner?: TabOwner; front?: boolean } = {},
): OpenResult {
  const parsed = normaliseAddress(address);
  if (!parsed.ok) return { ok: false, reason: "address" };
  const id = newTabId();
  const next = addTab(getTabs(), { id, threadId, owner, url: parsed.url }, { front });
  if (!next) return { ok: false, reason: "full" };
  setTabs(next);
  void load(id, parsed.url);
  return { ok: true, tabId: id };
}

/** Loads what the person typed in a tab's address bar. */
export function navigateTab(tabId: string, address: string): boolean {
  const parsed = normaliseAddress(address);
  if (!parsed.ok) return false;
  void load(tabId, parsed.url);
  return true;
}

export function closeTab(tabId: string): void {
  const bridge = browserBridge();
  release(tabId);
  placements.delete(tabId);
  setTabs((state) => removeTab(state, tabId));
  void bridge?.close(tabId).catch(() => undefined);
  relayout();
}

export function selectTab(tabId: string): void {
  setTabs((state) => frontTab(state, tabId));
  relayout();
}

export async function goBack(tabId: string): Promise<void> {
  await browserBridge()
    ?.go(tabId, -1)
    .catch(() => undefined);
}

export async function goForward(tabId: string): Promise<void> {
  await browserBridge()
    ?.go(tabId, 1)
    .catch(() => undefined);
}

/** Reloads a tab; one whose page never opened is loaded again from scratch. */
export async function reloadTab(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (!tab) return;
  if (!tab.live || tab.problem?.kind === "unreachable") {
    await load(tabId, tab.url);
    return;
  }
  setTabs((state) => patchTab(state, tabId, { problem: null }));
  await browserBridge()
    ?.reload(tabId)
    .catch(() => undefined);
}

export function setViewport(tabId: string, viewport: Viewport): void {
  setTabs((state) => patchTab(state, tabId, { viewport }));
  relayout();
}

// Placing pages.

/** Where the Browser tab shows its page now: the thread in front and its page area. */
type Stage = { threadId: string; rect: Rect; covered: boolean } | null;
let stage: Stage = null;

/**
 * The Browser tab's page area moved, resized, showed or hid (null: no
 * Browser tab on screen). `covered` hides the page while one of rein's own
 * dialogs or menus is open over it: a native page would draw on top.
 */
export function setStage(next: Stage): void {
  stage = next;
  relayout();
}

function sameLayout(a: TabLayout | undefined, b: TabLayout): boolean {
  return (
    !!a &&
    a.x === b.x &&
    a.y === b.y &&
    a.width === b.width &&
    a.height === b.height &&
    a.zoom === b.zoom &&
    a.visible === b.visible
  );
}

/** Shows the front tab of the thread on stage where the stage is, hides every other. */
function relayout(): void {
  const bridge = browserBridge();
  if (!bridge) return;
  const state = getTabs();
  for (const tab of state.tabs) {
    if (!tab.live) continue;
    const shown =
      !!stage &&
      !stage.covered &&
      tab.threadId === stage.threadId &&
      state.active[tab.threadId] === tab.id &&
      !tab.problem?.kind.startsWith("unreach");
    const previous = placements.get(tab.id);
    const layout: TabLayout =
      shown && stage
        ? { ...placePage(stage.rect, tab.viewport), visible: true }
        : { ...(previous ?? HIDDEN), visible: false };
    if (sameLayout(previous, layout)) continue;
    placements.set(tab.id, layout);
    void bridge.layout(tab.id, layout).catch(() => undefined);
  }
}

// What the shell reports.

function onShellEvent(event: TabEvent): void {
  const tab = findTab(getTabs(), event.tab);
  if (!tab) return;
  switch (event.kind) {
    case "loading":
      setTabs((state) =>
        patchTab(state, tab.id, { loading: true, url: shownUrl(event.url, tab.forwarded) }),
      );
      return;
    case "loaded":
      setTabs((state) =>
        patchTab(state, tab.id, { loading: false, url: shownUrl(event.url, tab.forwarded) }),
      );
      // A new page has no lock: put it back while the agent has the tab.
      if (tab.owner === "agent" && tab.control === "agent") void applyLock(tab.id, true);
      return;
    case "title":
      setTabs((state) => patchTab(state, tab.id, { title: event.title }));
      return;
    case "new_window":
      // A link that asks for a new window opens a tab beside its page.
      openTab(tab.threadId, shownUrl(event.url, tab.forwarded), { owner: tab.owner });
      return;
    case "blocked":
      setTabs((state) =>
        patchTab(state, tab.id, {
          problem: {
            kind: "refused",
            reason: event.reason === "app_origin" ? "app_origin" : "scheme",
          },
        }),
      );
      return;
  }
}

// The agent's tabs.

let lockLabel = "";

/** The words the lock shows over an agent's page (set by the pane in the active language). */
export function setLockLabel(label: string): void {
  lockLabel = label;
}

async function applyLock(tabId: string, on: boolean): Promise<void> {
  await browserBridge()
    ?.call(tabId, "lock", { on, label: lockLabel })
    .catch(() => undefined);
}

/** The person takes an agent's tab: the agent's input is refused until they give it back. */
export async function takeControl(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (tab?.owner !== "agent" || tab.control === "person") return;
  setTabs((state) => patchTab(state, tabId, { control: "person" }));
  await applyLock(tabId, false);
  await browserBridge()
    ?.focus(tabId)
    .catch(() => undefined);
}

/** The person gives an agent's tab back. */
export async function releaseControl(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (tab?.owner !== "agent" || tab.control === "agent") return;
  setTabs((state) => patchTab(state, tabId, { control: "agent" }));
  await applyLock(tabId, true);
}

// Picking and capturing.

const PICK_POLL_MS = 200;
const PICK_LIMIT_MS = 5 * 60 * 1000;

/** Picks one element in a tab; null when the person cancels or the tab goes. */
export async function pickElement(
  tabId: string,
  signal: AbortSignal,
): Promise<PickedElement | null> {
  const bridge = browserBridge();
  if (!bridge) return null;
  await bridge.call(tabId, "pickStart");
  await bridge.focus(tabId).catch(() => undefined);
  const until = Date.now() + PICK_LIMIT_MS;
  try {
    while (!signal.aborted && Date.now() < until) {
      await new Promise((resolve) => setTimeout(resolve, PICK_POLL_MS));
      if (!findTab(getTabs(), tabId)) return null;
      const answer = (await bridge.call(tabId, "pickPoll")) as {
        state?: string;
        element?: unknown;
      };
      if (answer?.state === "done") return readPicked(answer.element);
      if (answer?.state === "cancelled" || answer?.state === "idle") return null;
    }
    return null;
  } finally {
    if (signal.aborted || Date.now() >= until) {
      await bridge.call(tabId, "pickCancel").catch(() => undefined);
    }
  }
}

function trayKeyOf(threadId: string): string | null {
  const thread = getState().threads[threadId];
  return thread ? threadTrayKey(thread.host, threadId) : null;
}

/** A PNG of what the tab shows. */
export async function capture(tabId: string): Promise<Blob> {
  const bridge = browserBridge();
  // i18n-ignore-next-line: a developer-facing failure; the pane hides capture without a bridge
  if (!bridge) throw new Error("no browser");
  return bridge.screenshot(tabId);
}

/**
 * Adds a picked element to its thread's draft: a block of text naming it,
 * and a crop of the page around it when the page can be captured.
 */
export async function attachPicked(tabId: string, element: PickedElement): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (!tab) return;
  appendToComposer(tab.threadId, pickedText(element, tab.forwarded));
  const tray = trayKeyOf(tab.threadId);
  if (!tray) return;
  try {
    const image = await capture(tabId);
    const bitmap = await createImageBitmap(image);
    const rect = cropRect(element, bitmap.width, bitmap.height);
    bitmap.close();
    if (!rect) return;
    const file = await cropImage(image, rect, captureName("element", tab.url));
    addAttachmentFiles(tray, [file]);
  } catch {
    // The text alone still says which element was meant.
  }
}

/** Adds a screenshot of the tab to its thread's draft and opens it to draw on. */
export async function annotatePage(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  const tray = tab ? trayKeyOf(tab.threadId) : null;
  if (!tab || !tray) return;
  const image = await capture(tabId);
  const file = new File([image], captureName("page", tab.url), { type: "image/png" });
  const [key] = addAttachmentFiles(tray, [file]);
  if (key) requestAnnotate(key);
}
