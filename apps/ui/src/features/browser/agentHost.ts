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
 * thread may open another.
 *
 * Two more rules of ADR-275: a script runs only while the computer permits
 * scripts, and never in a tab the person has taken control of, even once it
 * is given back (they may have signed in there); an upload's files are the
 * ones the computer found on the call's thread, fetched from that computer.
 *
 * When a hosting session ends, the computer forgets
 * its agents' tabs, so this app closes them too (and lets go of their
 * forwards), including tabs whose page is still opening; the person's own
 * tabs stay.
 */

import { downloadBlob } from "@/features/attachments/download";
import { AttachmentUploader } from "@/features/attachments/upload";
import type {
  BrowserCallResult,
  BrowserDialog,
  BrowserFile,
  BrowserOp,
  BrowserTabStatus,
} from "@/gen";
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
import type { BrowserBridge } from "./bridge";
import {
  answerDialog,
  browserBridge,
  capture,
  closeTab,
  navigateTab,
  openTab,
  requestOf,
  setAppearance,
  setViewport,
  threadAddress,
} from "./controller";
import { isRecording, startRecording, takeRecording } from "./recording";
import {
  type BrowserTab,
  findTab,
  getTabs,
  newTabId,
  subscribeTabs,
  type TabProblem,
} from "./tabs";
import { presetOf, resized } from "./viewport";

/** Longest a page may take to load before the agent hears what it has. */
const LOAD_WAIT_MS = 20_000;
/** Screenshots are scaled down to at most this many pixels across. */
const SHOT_WIDTH = 1280;
const SNAPSHOT_CHARS = 48_000;
/** Page errors a snapshot ends with: the newest, each cut to this many characters. */
const ERRORS_SHOWN = 20;
const ERROR_CHARS = 300;
/**
 * The operations this app knows (`BROWSER_HOST_VERSION` in rein-protocol). It
 * offers `page_actions` too, for a computer that knows those and no versions.
 */
const HOST_VERSION = 3;
/** How often a wait looks at the page. */
const WAIT_POLL_MS = 150;
/** Longest a wait may take; the computer gives a call 45 seconds. */
const WAIT_MAX_MS = 30_000;
/** Between the steps of a drag, so the page can draw. */
const DRAG_STEP_MS = 60;
/** For the shell to lay a page out anew. */
const LAYOUT_MS = 200;
/** For a page's next dialog to show after one is answered. */
const NEXT_DIALOG_MS = 150;
/** Bytes of a file per call into the page: its base64 fits the shell's script limit. */
const FILE_PART = 96 * 1024;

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
  /** The computer permits scripts in its agents' tabs. */
  let scripts = false;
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
      const settings =
        answer && typeof answer === "object" && "settings" in answer
          ? (answer as { settings: { agent_access: boolean; scripts?: boolean } }).settings
          : null;
      const on = settings?.agent_access === true;
      if (!live || mine !== turn) return;
      scripts = on && settings?.scripts === true;
      if (!on) {
        if (accepted) {
          stopHosting();
          await client.request({ type: "browser", request: { type: "host", enabled: false } });
        }
        return;
      }
      await client.request({
        type: "browser",
        request: { type: "host", enabled: true, version: HOST_VERSION, page_actions: true },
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
    scripts = settings.agent_access && settings.scripts === true;
    if (!settings.agent_access) {
      turn += 1;
      stopHosting();
      return;
    }
    void offer();
  });
  const offCall = client.onBrowserCall((call) => {
    const result: Promise<BrowserCallResult> = accepted
      ? answer(call, machine, {
          opened: (tab) => held.add(tab),
          scripts: () => scripts,
          client,
        })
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
  const fields: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(extra)) {
    if (value !== undefined) fields[key] = value;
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
      // A dialog keeps a page from loading any further until it is answered.
      return tab.problem || tab.dialog || (tab.live && !tab.loading) ? tab : null;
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
  if (tab.problem) {
    const code =
      tab.problem.kind === "unreachable"
        ? "unreachable"
        : tab.problem.kind === "failed"
          ? "failed"
          : "refused";
    return err(code, problemText(tab.problem));
  }
  if (tab.download) return err("refused", "it is a file download, which agents' tabs refuse");
  return ok({
    tab: tab.id,
    url: tab.url,
    title: tab.title || undefined,
    dialog: wireDialog(tab),
  });
}

function problemText(problem: TabProblem): string {
  switch (problem.kind) {
    case "refused":
      return problem.reason;
    case "unreachable":
      return `${problem.reason}:${problem.port}`;
    case "form":
      return `form:${problem.port}`;
    case "failed":
      return problem.message;
  }
}

/** The tab's open dialog as the protocol carries it. */
function wireDialog(tab: BrowserTab | null): BrowserDialog | undefined {
  const dialog = tab?.dialog;
  if (!dialog) return undefined;
  const { kind, message, defaultText } = dialog;
  return defaultText === null ? { kind, message } : { kind, message, default_text: defaultText };
}

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** What the page runtime answers an agent's action with. */
type PageAnswer = {
  ok?: boolean;
  error?: string;
  message?: string;
  picker?: boolean;
  selected?: string[];
  missing?: string;
  options?: string[];
  taken?: boolean;
  met?: boolean;
  /** `hasText`'s answer, as `met` is `check`'s. */
  found?: boolean;
  url?: string;
  text?: string;
  truncated?: boolean;
  x?: number;
  y?: number;
  maxX?: number;
  maxY?: number;
  width?: number;
  height?: number;
};

/**
 * Waits for `run`, a call into the page, or for the page to open a dialog: a
 * click that asks "Are you sure?" answers only once the dialog is.
 */
async function act(tabId: string, run: Promise<unknown>): Promise<PageAnswer | null | "dialog"> {
  // Late, once the dialog is answered or the shell gave up on it.
  run.catch(() => undefined);
  let off: (() => void) | null = null;
  const dialog = new Promise<"dialog">((resolve) => {
    const look = () => {
      if (findTab(getTabs(), tabId)?.dialog) resolve("dialog");
    };
    off = subscribeTabs(look);
    look();
  });
  try {
    return (await Promise.race([run, dialog])) as PageAnswer | null | "dialog";
  } finally {
    (off as (() => void) | null)?.();
  }
}

/** Names in a row, for the agent. */
// i18n-ignore-next-line: an agent reads this, never the person
const listed = (names: readonly string[]) => names.join(", ");

const PAGE_ERRORS: Record<string, string> = {
  not_editable: "that element takes no text; use browser_click on it instead",
  read_only: "that field is read-only",
  bad_value: "that field does not accept this value; check the format it wants",
  file_input: "that is a file input; use browser_upload",
  not_select: "that element is not a native dropdown; click it and its options instead",
  one_option: "that dropdown takes one option",
  disabled: "that element is disabled",
  no_file_input: "that element is no file input and opened no file picker",
  one_file: "that input takes one file",
  not_taken: "the page did not take the files",
  incomplete: "the page changed while the files were on their way; try again",
  bad_selector: "that is not a CSS selector the page understands",
  no_page: "the tab shows no page yet",
  no_drag: "the page changed during the drag",
  promise: "the script answered with a promise; it must finish at once",
  not_guarded: "this page's cookies and storage cannot be kept from a script, so none runs",
};

function pageError(answer: PageAnswer | null): BrowserCallResult {
  const error = answer?.error;
  if (error === "stale") return err("stale_element");
  if (error === "no_option") {
    const offered = Array.isArray(answer?.options) ? answer.options.slice(0, 50) : [];
    const options = listed(offered.map((option) => pageWords(option, 80)));
    // Typing into a list names no option of its own (`browser_type`).
    const missing = answer?.missing;
    const none = missing === undefined ? "no such option" : `no option ${pageWords(missing, 80)}`;
    return err("failed", `${none}; it has ${options}`);
  }
  if (error === "threw") return err("failed", `the script threw: ${answer?.message ?? ""}`);
  if (error === undefined) return err("failed", "the page did not answer");
  // Anything else is the page's own words.
  return err("failed", PAGE_ERRORS[error] ?? `the page answered ${pageWords(error, 200)}`);
}

/** An action's success: where the tab is, `note`, and a dialog it led to. */
function acted(tabId: string, note?: string): BrowserCallResult {
  const tab = findTab(getTabs(), tabId);
  return ok({ tab: tabId, url: tab?.url, note, dialog: wireDialog(tab) });
}

/** The words for an app whose shell is older than its view. */
function shellError(caught: unknown): BrowserCallResult {
  const words = caught instanceof Error ? caught.message : String(caught);
  return err(
    "failed",
    /command \S+ not found/i.test(words)
      ? "this rein desktop app is too old for that; the person has to update it"
      : words,
  );
}

function base64(bytes: Uint8Array): string {
  let text = "";
  for (let i = 0; i < bytes.length; i += 8192) {
    text += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return btoa(text);
}

/**
 * Fetches `files` from the call's computer and hands them to the page. Their
 * ids come from that computer, which found them on the call's thread; the
 * app reads no file of its own.
 */
async function uploadFiles(
  bridge: BrowserBridge,
  client: ReinClient,
  own: () => BrowserTab | BrowserCallResult,
  tabId: string,
  element: string,
  files: BrowserFile[],
): Promise<BrowserCallResult> {
  const id = newTabId();
  for (const [index, file] of files.entries()) {
    const { bytes } = await downloadBlob(client, file.id);
    if (bytes.length !== file.size) return err("failed", `${file.name} did not arrive whole`);
    for (let at = 0; at < bytes.length; at += FILE_PART) {
      // Taken over, closed or stopped by a dialog meanwhile: nothing more goes in.
      const tab = own();
      if (isResult(tab)) return tab;
      const data = base64(bytes.subarray(at, at + FILE_PART));
      const part = await act(tabId, bridge.call(tabId, "filePart", { id, file: index, data }));
      if (part === "dialog") return dialogOpen(findTab(getTabs(), tabId));
      if (!part?.ok) return pageError(part);
    }
  }
  const tab = own();
  if (isResult(tab)) return tab;
  const answer = await act(
    tabId,
    bridge.call(tabId, "upload", {
      id,
      ref: element,
      files: files.map(({ name, mime, size }) => ({ name, mime, size })),
    }),
  );
  if (answer !== "dialog" && !answer?.ok) return pageError(answer);
  return acted(tabId, `uploaded: ${listed(files.map((file) => file.name))}`);
}

function dialogOpen(tab: BrowserTab | null): BrowserCallResult {
  const dialog = tab?.dialog;
  return err("dialog_open", dialog ? `${dialog.kind} ${JSON.stringify(dialog.message)}` : "");
}

/**
 * Looks at the page until what `op` waits for is there. `wait_for` asks for
 * the page's text alone, whatever its case.
 */
async function waitFor(
  bridge: BrowserBridge,
  own: () => BrowserTab | BrowserCallResult,
  op: Extract<BrowserOp, { op: "wait" | "wait_for" }>,
): Promise<BrowserCallResult> {
  const look = (tabId: string) =>
    op.op === "wait_for"
      ? bridge.call(tabId, "hasText", { text: op.text })
      : bridge.call(tabId, "check", { selector: op.selector, text: op.text });
  const url = op.op === "wait" ? op.url : undefined;
  const inPage = op.op === "wait_for" || !!(op.selector || op.text);
  const wait = Math.min(op.timeout_ms, WAIT_MAX_MS);
  const until = Date.now() + wait;
  for (;;) {
    const tab = own();
    if (isResult(tab)) return tab;
    if (tab.dialog) return dialogOpen(tab);
    // A page between two documents answers nothing yet: not met.
    const answer = await act(
      tab.id,
      look(tab.id).catch(() => null),
    );
    if (answer === "dialog") return dialogOpen(findTab(getTabs(), tab.id));
    if (answer?.error === "bad_selector") return pageError(answer);
    const there = !url || (!!answer?.url && threadAddress(tab.id, answer.url).includes(url));
    // A page still loading shows nothing yet, which is not "gone".
    const early = op.op === "wait_for" && op.gone && !!findTab(getTabs(), tab.id)?.loading;
    const dom = !inPage || (!early && (answer?.met ?? answer?.found) === !op.gone);
    if (answer && !answer.error && there && dom) {
      return ok({
        tab: tab.id,
        url: answer.url ? threadAddress(tab.id, answer.url) : tab.url,
        note: "the condition holds",
      });
    }
    const left = until - Date.now();
    if (left <= 0) {
      // A computer that knows only `page_actions` cannot read `timed_out`.
      return op.op === "wait_for"
        ? err("failed", `the text ${op.gone ? "is still there" : "did not appear in time"}`)
        : err("timed_out", `after ${wait} ms at ${tab.url}`);
    }
    await sleep(Math.min(WAIT_POLL_MS, left));
  }
}

async function pageSize(bridge: BrowserBridge, tab: BrowserTab): Promise<PageAnswer | null> {
  if (!tab.live || tab.dialog) return null;
  const answer = await act(
    tab.id,
    bridge.call(tab.id, "inspect").catch(() => null),
  );
  return answer === "dialog" || !answer?.width || !answer.height ? null : answer;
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

/** What an agent may ask of a tab whose page a dialog holds still. */
const DURING_DIALOG: readonly BrowserOp["op"][] = ["status", "dialog", "record_stop", "close"];

/** What only reads the tab, or closes it: allowed while the person has it. */
const NO_CONTROL: readonly BrowserOp["op"][] = [
  "snapshot",
  "screenshot",
  "status",
  "wait",
  "wait_for",
  "record_stop",
  "close",
];

/**
 * Does what one call asks, within the rules above, for the computer
 * `machine` (null: the one in front, as in tests). `opened` hears an `open`'s
 * tab as soon as it exists, before its page has loaded. `scripts` says
 * whether that computer permits scripts now, and `client` is its connection,
 * which an upload's files come from.
 */
export async function answer(
  call: BrowserCall,
  machine: MachineKey | null = null,
  {
    opened: onOpened,
    scripts = () => false,
    client = null,
  }: {
    opened?: (tab: string) => void;
    scripts?: () => boolean;
    client?: ReinClient | null;
  } = {},
): Promise<BrowserCallResult> {
  const op: BrowserOp = call.op;
  // The computer's own browser has profiles (ADR-283), and is never asked here.
  if (op.op === "open_profile") return err("failed", "this app has no such profile");
  const bridge = browserBridge();
  if (!bridge) return err("failed", "this app has no browser");
  /** The call's tab while it may use it, asked again after every wait. */
  const own = (): BrowserTab | BrowserCallResult =>
    op.op === "open"
      ? err("no_tab")
      : agentTab(call.threadId, op.tab, { typing: !NO_CONTROL.includes(op.op), machine });
  /** One call into the page, and its result. */
  const page = async (
    tab: BrowserTab,
    run: Promise<unknown>,
    note?: (answer: PageAnswer) => string | undefined,
  ): Promise<BrowserCallResult> => {
    const answer = await act(tab.id, run);
    if (answer === "dialog") return acted(tab.id);
    if (!answer?.ok) return pageError(answer);
    const picker = answer.picker
      ? "it opens a file picker, which stays shut: use browser_upload on the same element"
      : undefined;
    return acted(tab.id, picker ?? note?.(answer));
  };
  try {
    if (op.op !== "open") {
      const tab = own();
      if (isResult(tab)) return tab;
      if (tab.dialog && !DURING_DIALOG.includes(op.op)) return dialogOpen(tab);
    }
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
        const tab = own();
        if (isResult(tab)) return tab;
        if (!navigateTab(tab.id, op.url)) return err("refused", "not an http or https address");
        // Bound now, as the load starts: a later request's page is not this call's.
        return loadedResult(await settled(tab.id, requestOf(tab.id)));
      }
      case "snapshot": {
        const tab = own();
        if (isResult(tab)) return tab;
        const seen = (await bridge.call(tab.id, "snapshot", { maxChars: SNAPSHOT_CHARS })) as {
          text?: string;
          url?: string;
          title?: string;
          truncated?: boolean;
          errors?: unknown;
          error?: string;
        } | null;
        if (!seen || seen.error) return pageError(seen);
        const refused = findTab(getTabs(), tab.id)?.download;
        const text = [
          seen.text ?? "",
          seen.truncated ? "\n- (the page goes on)" : "",
          refused
            ? `\n- (the page started a download, ${pageWords(refused.name, 120)}, which agents' tabs refuse)`
            : "",
          errorLines(seen.errors),
        ].join("");
        return ok({ tab: tab.id, url: tab.url, title: seen.title || undefined, text });
      }
      case "screenshot": {
        const tab = own();
        if (isResult(tab)) return tab;
        return await screenshot(tab.id);
      }
      case "status": {
        const tab = own();
        if (isResult(tab)) return tab;
        const size = await pageSize(bridge, tab);
        // As it is now: it may have changed while the page answered.
        const now = own();
        if (isResult(now)) return now;
        const preset = presetOf(now.viewport);
        const dialog = wireDialog(now);
        const status: BrowserTabStatus = {
          owner: now.owner,
          control: now.control,
          loading: now.loading,
          appearance: now.appearance,
          // The one profile an agent's tab has: it keeps nothing.
          profile: "private",
          scripts: scripts() && !now.personUsed,
          recording: isRecording(now.id),
          ...(preset ? { preset } : {}),
          ...(size?.width && size.height ? { width: size.width, height: size.height } : {}),
          ...(dialog ? { dialog } : {}),
          ...(now.problem ? { problem: problemText(now.problem) } : {}),
        };
        return ok({ tab: now.id, url: now.url, title: now.title || undefined, status });
      }
      case "wait":
      case "wait_for":
        return await waitFor(bridge, own, op);
      case "click": {
        const tab = own();
        if (isResult(tab)) return tab;
        const { element: ref, button, count, modifiers } = op;
        return await page(tab, bridge.call(tab.id, "click", { ref, button, count, modifiers }));
      }
      case "type": {
        const tab = own();
        if (isResult(tab)) return tab;
        const { element: ref, text, submit } = op;
        return await page(tab, bridge.call(tab.id, "type", { ref, text, submit }));
      }
      case "press": {
        const tab = own();
        if (isResult(tab)) return tab;
        const { element: ref, key, modifiers } = op;
        return await page(tab, bridge.call(tab.id, "press", { ref, key, modifiers }));
      }
      case "hover": {
        const tab = own();
        if (isResult(tab)) return tab;
        return await page(tab, bridge.call(tab.id, "hover", { ref: op.element }));
      }
      case "select": {
        const tab = own();
        if (isResult(tab)) return tab;
        const run = bridge.call(tab.id, "select", { ref: op.element, values: op.values });
        return await page(tab, run, (answer) => `chosen: ${listed(answer.selected ?? [])}`);
      }
      case "scroll": {
        const tab = own();
        if (isResult(tab)) return tab;
        const { element: ref, dx, dy, to, direction } = op;
        return await page(
          tab,
          bridge.call(tab.id, "scroll", { ref, dx, dy, to, direction }),
          ({ x, y, maxX, maxY }) =>
            `scrolled to ${y} of ${maxY} down${maxX ? `, ${x} of ${maxX} across` : ""}`,
        );
      }
      case "drag": {
        let result: BrowserCallResult = err("failed");
        for (const step of ["start", "over", "drop"] as const) {
          const tab = own();
          if (isResult(tab)) {
            // Taken over or closed mid-drag: the page lets go of it.
            if (step !== "start") {
              void bridge.call(op.tab, "drag", { step: "cancel" }).catch(() => undefined);
            }
            return tab;
          }
          const run = bridge.call(tab.id, "drag", { step, from: op.from, to: op.to });
          result = await page(tab, run, (answer) =>
            answer.taken === false ? "the page did not take the drop there" : undefined,
          );
          if (result.result === "err" || result.dialog) return result;
          if (step !== "drop") await sleep(DRAG_STEP_MS);
        }
        return result;
      }
      case "upload": {
        if (!client) return err("failed", "no computer to fetch the files from");
        return await uploadFiles(bridge, client, own, op.tab, op.element, op.files);
      }
      case "dialog": {
        const tab = own();
        if (isResult(tab)) return tab;
        if (!tab.dialog) return err("failed", "the page has no dialog open");
        if (!(await answerDialog(tab.id, tab.dialog.id, op.accept, op.text ?? null))) {
          return err("failed", "that dialog is no longer open");
        }
        await sleep(NEXT_DIALOG_MS);
        return acted(tab.id, op.accept ? "accepted" : "cancelled");
      }
      case "resize": {
        const tab = own();
        if (isResult(tab)) return tab;
        const viewport = resized(tab.viewport, op);
        if (!viewport) {
          return err(
            "failed",
            "the tab fills the panel, so it has no size to turn; give a preset or a width and height",
          );
        }
        setViewport(tab.id, viewport);
        await sleep(LAYOUT_MS);
        const size = await pageSize(bridge, findTab(getTabs(), tab.id) ?? tab);
        return acted(tab.id, size ? `the page is now ${size.width} × ${size.height}` : undefined);
      }
      case "appearance": {
        const tab = own();
        if (isResult(tab)) return tab;
        try {
          await setAppearance(tab.id, op.scheme);
        } catch (caught) {
          return shellError(caught);
        }
        return acted(tab.id, `appearance: ${op.scheme}`);
      }
      case "evaluate": {
        const tab = own();
        if (isResult(tab)) return tab;
        if (!scripts()) return err("not_allowed", "the computer does not permit scripts");
        if (tab.personUsed) {
          return err("not_allowed", "the person has used this tab; open a new one for scripts");
        }
        const answer = await act(tab.id, bridge.evaluate(tab.id, op.script));
        if (answer === "dialog") return acted(tab.id);
        if (!answer) return err("failed", "the script did not run; check its syntax");
        if (!answer.ok) return pageError(answer);
        return ok({
          tab: tab.id,
          url: findTab(getTabs(), tab.id)?.url,
          text: answer.truncated ? `${answer.text}\n(cut)` : answer.text,
        });
      }
      case "record_start": {
        const tab = own();
        if (isResult(tab)) return tab;
        if (isRecording(tab.id)) return err("failed", "this tab is already being recorded");
        const started = await startRecording(
          tab.id,
          () => capture(tab.id),
          () => {
            const now = findTab(getTabs(), tab.id);
            if (!now) return "gone";
            return now.control === "person" ? "wait" : "yes";
          },
        );
        return started
          ? acted(tab.id, "recording; stop it with browser_record_stop, or it ends in 5 minutes")
          : err("failed", "this computer's web view cannot record video");
      }
      case "record_stop": {
        const tab = own();
        if (isResult(tab)) return tab;
        if (!client) return err("failed", "no computer to send the video to");
        const video = await takeRecording(tab.id)?.finish();
        if (!video) return err("failed", "this tab is not being recorded");
        const blob = await new AttachmentUploader(client, video.file).start();
        if (!blob) return err("failed", "the video did not reach the computer");
        const { id, name, mime, size } = blob;
        return ok({
          tab: tab.id,
          note: `recorded ${video.seconds} seconds`,
          file: { id, name, mime, size },
        });
      }
      case "close": {
        const tab = own();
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
