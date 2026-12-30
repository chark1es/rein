import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientFrame, ResponseBody, TerminalExit, TerminalExitNotice } from "@/gen";
import {
  type BinaryFrame,
  BinaryKind,
  decodeBinaryFrame,
  encodeBinaryFrame,
  ptyInputReplySeq,
} from "@/lib/client/binary";
import { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import type { TransportHandlers } from "@/lib/client/types";
import { ensureNamespaces, i18n } from "@/lib/i18n";
import type { TerminalControllerOptions, TerminalShellChoice } from "./terminal-controller";
import { SNAPSHOT_ORDINAL_BASE } from "./terminal-reply";

await ensureNamespaces(["thread"]);

/**
 * xterm is replaced by a fake that records the callbacks the controller
 * registers, so the test can act like the parser and like typing.
 */
const fakes = vi.hoisted(() => {
  class FakeTerminal {
    static last: FakeTerminal | null = null;
    dataHandler: ((data: string) => void) | null = null;
    csi = new Map<string, (params: unknown[]) => boolean>();
    osc = new Map<number, (data: string) => boolean>();
    cols = 80;
    rows = 24;
    options: Record<string, unknown>;

    constructor(options: Record<string, unknown> = {}) {
      this.options = { ...options };
      FakeTerminal.last = this;
    }
    unicode = {
      registered: [] as string[],
      activeVersion: "6",
      register(provider: { version: string }) {
        this.registered.push(provider.version);
      },
    };
    modes = { applicationCursorKeysMode: false, mouseTrackingMode: "none" };
    buffer = { active: { type: "normal", viewportY: 0 } };
    registerLinkProvider() {
      return { dispose: () => undefined };
    }
    onSelectionChange() {
      return { dispose: () => undefined };
    }
    onRender() {
      return { dispose: () => undefined };
    }

    parser = {
      registerCsiHandler: (
        id: { final: string; prefix?: string; intermediates?: string },
        callback: (params: unknown[]) => boolean,
      ) => {
        const key = `${id.prefix ?? ""}|${id.intermediates ?? ""}|${id.final}`;
        this.csi.set(key, callback);
        return { dispose: () => this.csi.delete(key) };
      },
      registerOscHandler: (ident: number, callback: (data: string) => boolean) => {
        this.osc.set(ident, callback);
        return { dispose: () => this.osc.delete(ident) };
      },
      registerDcsHandler: () => ({ dispose: () => undefined }),
    };

    open(): void {}
    loadAddon(): void {}
    onData(callback: (data: string) => void) {
      this.dataHandler = callback;
      return { dispose: () => undefined };
    }
    onTitleChange() {
      return { dispose: () => undefined };
    }
    resizeHandler: (() => void) | null = null;
    onResize(callback: () => void) {
      this.resizeHandler = callback;
      return { dispose: () => undefined };
    }
    binaryHandler: ((data: string) => void) | null = null;
    onBinary(callback: (data: string) => void) {
      this.binaryHandler = callback;
      return { dispose: () => undefined };
    }
    /** Every reset, so a test can see a re-attach start the screen over. */
    resets = 0;
    /** Every write, in order, as text. */
    written: string[] = [];
    keyHandler: ((event: KeyboardEvent) => boolean) | null = null;
    /** xterm's helper textarea, as far as the controller touches it. */
    textarea = {
      attributes: new Map<string, string>(),
      setAttribute(name: string, value: string) {
        this.attributes.set(name, value);
      },
    };
    attachCustomKeyEventHandler(handler: (event: KeyboardEvent) => boolean): void {
      this.keyHandler = handler;
    }
    selection = "";
    hasSelection(): boolean {
      return this.selection !== "";
    }
    getSelection(): string {
      return this.selection;
    }
    clearSelection(): void {
      this.selection = "";
    }
    private writeCallbacks: Array<(() => void) | undefined> = [];
    write(data: string | Uint8Array, callback?: () => void): void {
      this.written.push(typeof data === "string" ? data : new TextDecoder().decode(data));
      // xterm's WriteBuffer keeps writes queued and parses them later, in the
      // order they were handed in. A write without a callback gives the test
      // nothing to observe, so only the callbacks are queued.
      if (callback) this.writeCallbacks.push(callback);
    }
    focus(): void {}
    reset(): void {
      this.resets += 1;
    }
    dispose(): void {}

    /** Acts like xterm finishing the oldest chunk it was given. */
    finishWrite() {
      this.writeCallbacks.shift()?.();
    }

    /** Acts like the program sending a query. */
    query(id: { final: string; prefix?: string; intermediates?: string }, params: unknown[] = []) {
      return this.csi.get(`${id.prefix ?? ""}|${id.intermediates ?? ""}|${id.final}`)?.(params);
    }

    /** Acts like xterm answering through onData, or the person typing. */
    input(data: string) {
      this.dataHandler?.(data);
    }

    paste(data: string) {
      if (!this.options.disableStdin) this.input(data);
    }

    /** Acts like xterm reporting a legacy mouse event, one char per byte. */
    binaryInput(data: string) {
      this.binaryHandler?.(data);
    }
  }

  return { FakeTerminal };
});

const toasts = vi.hoisted(() => ({
  pushed: [] as Array<{ title: string; variant?: string; action?: { onClick: () => void } }>,
  dismissed: [] as unknown[],
}));

vi.mock("@xterm/xterm", () => ({ Terminal: fakes.FakeTerminal }));
vi.mock("@/lib/toast", () => ({
  pushToast: (input: { title: string; variant?: string }) => {
    toasts.pushed.push(input);
    return input.title;
  },
  dismissToast: (id: unknown) => toasts.dismissed.push(id),
}));
const fit = vi.hoisted(() => vi.fn());
vi.mock("@xterm/addon-fit", () => ({
  FitAddon: class {
    fit = fit;
  },
}));
const search = vi.hoisted(() => ({
  results: null as null | ((results: { resultIndex: number; resultCount: number }) => void),
  asked: [] as Array<{ query: string; incremental: boolean | undefined }>,
  cleared: 0,
}));
vi.mock("@xterm/addon-search", () => ({
  SearchAddon: class {
    onDidChangeResults(listener: typeof search.results) {
      search.results = listener;
      return { dispose: () => undefined };
    }
    findNext(query: string, options: { incremental?: boolean }) {
      search.asked.push({ query, incremental: options.incremental });
    }
    clearDecorations() {
      search.cleared += 1;
    }
  },
}));
const links = vi.hoisted(() => ({
  click: null as null | ((event: MouseEvent, uri: string) => void),
}));
vi.mock("@xterm/addon-web-links", () => ({
  WebLinksAddon: class {
    constructor(click: typeof links.click) {
      links.click = click;
    }
  },
}));
vi.mock("@xterm/addon-webgl", () => ({ WebglAddon: class {} }));

const { INPUT_CHUNK_BYTES, PENDING_FRAMES_MAX, TerminalController } = await import(
  "./terminal-controller"
);

const TERMINAL_INFO = {
  terminal_id: "term_test",
  stream_id: 7,
  thread_id: null,
  host: "host_test",
  cwd: "/tmp",
  shell: "/bin/sh",
  cols: 80,
  rows: 24,
  alive: true,
  viewers: 1,
  exit: null,
};

const EXIT_NOTICE: TerminalExitNotice = {
  terminal_id: TERMINAL_INFO.terminal_id,
  thread_id: null,
  exit: { status: 0, signal: null, at: "2026-12-17T00:00:00Z" },
};

type BinarySink = { handler: ((data: ArrayBuffer) => void) | null };

function fakeClient(
  sent: BinaryFrame[],
  binary: BinarySink,
  startSeq = 0,
  requests: Array<Record<string, unknown>> = [],
  exit: TerminalExit | null = null,
  snapshot = "",
) {
  return {
    terminalPaste: true,
    getSnapshot: () => ({ status: "online" }),
    request: async (body: { type: string; reply_positions_v2?: boolean }) => {
      requests.push(body);
      if (body.type === "terminal_open") {
        return { type: "terminal_opened", terminal: TERMINAL_INFO };
      }
      if (body.type === "terminal_attach") {
        if (body.reply_positions_v2 !== true) {
          throw new Error("attach must declare protocol 2 reply positions");
        }
        return {
          type: "terminal_attached",
          terminal: exit ? { ...TERMINAL_INFO, alive: false, exit } : TERMINAL_INFO,
          snapshot,
          start_seq: startSeq,
        };
      }
      return { type: "ack" };
    },
    onBinary: (handler: (data: ArrayBuffer) => void) => {
      binary.handler = handler;
      return () => undefined;
    },
    onTerminalEvent: () => () => undefined,
    onStatus: () => () => undefined,
    onReady: () => () => undefined,
    onSessionEnd: () => () => undefined,
    sendBinary: (bytes: Uint8Array) => {
      const frame = decodeBinaryFrame(bytes);
      if (frame) sent.push(frame);
    },
  } as unknown as ReinClient;
}

/** The element xterm opens in: never laid out, so nothing is fitted. */
function surface(): HTMLElement {
  return Object.assign(new EventTarget(), {
    clientWidth: 0,
    clientHeight: 0,
    querySelector: () => null,
  }) as unknown as HTMLElement;
}

async function startController(
  sent: BinaryFrame[],
  startSeq = 0,
  extra: {
    requests?: Array<Record<string, unknown>>;
    shell?: TerminalShellChoice | null;
    onShell?: (shell: string) => void;
    inputDescribedBy?: string;
    attachTo?: string;
    /** Another view on the same connection. */
    client?: ReinClient;
    /** The terminal had already exited when it was attached. */
    exit?: TerminalExit;
    /** The inline snapshot in the attach reply. */
    snapshot?: string;
    /** Callbacks and switches of the view, as they are. */
    view?: Partial<TerminalControllerOptions>;
  } = {},
) {
  const controller = new TerminalController();
  const binary: BinarySink = { handler: null };
  await controller.start({
    client:
      extra.client ??
      fakeClient(sent, binary, startSeq, extra.requests, extra.exit ?? null, extra.snapshot),
    threadId: null,
    host: "host_test",
    cwd: "/tmp",
    element: surface(),
    shell: extra.shell ?? null,
    ...extra.view,
    ...(extra.onShell ? { onShell: extra.onShell } : {}),
    ...(extra.inputDescribedBy ? { inputDescribedBy: extra.inputDescribedBy } : {}),
    ...(extra.attachTo ? { attachTo: extra.attachTo } : {}),
  });
  const term = fakes.FakeTerminal.last;
  if (!term) throw new Error("xterm was not created");
  return { controller, term, binary };
}

const payload = (frame: BinaryFrame) => new TextDecoder().decode(frame.payload);

/** Delivers one PTY output chunk the way the client does. */
function pushOutput(binary: BinarySink, seq: number, text: string): void {
  pushFrame(binary, BinaryKind.PtyOutput, seq, text);
}

/** Delivers a snapshot frame the way a resync does. */
function pushSnapshot(binary: BinarySink, seq: number, text = ""): void {
  pushFrame(binary, BinaryKind.PtySnapshot, seq, text);
}

function historyPart(binary: BinarySink, seq: number, start: number, end: number): void {
  const data = new TextEncoder().encode("history");

  const payload = new Uint8Array(8 + end - start);
  const header = new DataView(payload.buffer);
  header.setUint32(0, start, true);
  header.setUint32(4, data.length, true);
  payload.set(data.subarray(start, end), 8);
  const bytes = encodeBinaryFrame({
    kind: BinaryKind.PtySnapshotPart,
    streamId: TERMINAL_INFO.stream_id,
    seq,
    payload,
  });
  binary.handler?.(bytes.buffer as ArrayBuffer);
}

function pushFrame(binary: BinarySink, kind: BinaryFrame["kind"], seq: number, text: string): void {
  const bytes = encodeBinaryFrame({
    kind,
    streamId: TERMINAL_INFO.stream_id,
    seq,
    payload: new TextEncoder().encode(text),
  });
  const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  binary.handler?.(buffer as ArrayBuffer);
}

describe("terminal controller query replies", () => {
  beforeEach(() => {
    Object.defineProperty(globalThis, "window", {
      value: Object.assign(new EventTarget(), {
        matchMedia: () => ({
          matches: false,
          addEventListener: () => undefined,
          removeEventListener: () => undefined,
        }),
      }),
      configurable: true,
    });
    const classList = { contains: () => false };
    Object.defineProperty(globalThis, "document", {
      value: Object.assign(new EventTarget(), {
        documentElement: {
          getAttribute: () => null,
          classList,
        },
      }),
      configurable: true,
    });
    Object.defineProperty(globalThis, "MutationObserver", {
      value: class {
        observe(): void {}
        disconnect(): void {}
      },
      configurable: true,
    });
  });

  afterEach(() => {
    Reflect.deleteProperty(globalThis, "window");
    Reflect.deleteProperty(globalThis, "document");
    Reflect.deleteProperty(globalThis, "MutationObserver");
  });

  it("applies a multipart snapshot once, including a split UTF-8 character", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const { term, controller, binary } = await startController([], 0, { requests });
    expect(requests.find((body) => body.type === "terminal_attach")?.snapshot_parts).toBe(true);
    const write = vi.spyOn(term, "write");
    const reset = vi.spyOn(term, "reset");
    const data = new TextEncoder().encode("日本語");
    const part = (seq: number, start: number, end: number, total = data.length) => {
      const payload = new Uint8Array(8 + end - start);
      const header = new DataView(payload.buffer);
      header.setUint32(0, start, true);
      header.setUint32(4, total, true);
      payload.set(data.subarray(start, end), 8);
      const bytes = encodeBinaryFrame({
        kind: BinaryKind.PtySnapshotPart,
        streamId: TERMINAL_INFO.stream_id,
        seq,
        payload,
      });
      binary.handler?.(bytes.buffer as ArrayBuffer);
    };
    part(1, 0, 2, 0xffff_ffff);
    part(2, 0, 2);
    part(2, 3, data.length); // gap
    part(3, 0, 2);
    part(4, 2, data.length); // wrong sequence
    part(5, 0, 2);
    expect(reset).not.toHaveBeenCalled();
    expect(write).not.toHaveBeenCalled();
    part(5, 2, data.length);
    expect(reset).toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith(data, expect.any(Function));
    term.finishWrite();
    // The daemon holds the credit window until the whole snapshot is acked.
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(requests).toContainEqual(
      expect.objectContaining({ type: "terminal_ack", up_to_chunk: 5 }),
    );
    pushOutput(binary, 5, "covered");
    pushOutput(binary, 6, "next");
    expect(write).toHaveBeenCalledTimes(2);
    expect(write).toHaveBeenLastCalledWith(new TextEncoder().encode("next"), expect.any(Function));
    controller.dispose();
  });

  it("shows the exit line again after a snapshot lands on a finished terminal", async () => {
    const exit = { status: 3, signal: null } as TerminalExit;
    const log: string[] = [];
    const exitLine = "[process exited with status 3]";
    const { term, controller, binary } = await startController([], 0, { exit });
    const spyWrite = vi.spyOn(term, "write").mockImplementation((data) => {
      const text = typeof data === "string" ? data : new TextDecoder().decode(data);
      log.push(text.includes(exitLine) ? "exit" : `write:${text}`);
    });
    vi.spyOn(term, "reset").mockImplementation(() => log.push("reset"));

    // The attach reply came with an empty snapshot; the history follows in parts.
    historyPart(binary, 4, 0, 3);
    historyPart(binary, 4, 3, 7);
    expect(log).toEqual(["reset", "write:history", "exit"]);

    // A late resync snapshot keeps it too.
    pushSnapshot(binary, 9, "screen");
    expect(log.slice(3)).toEqual(["reset", "write:screen", "exit"]);
    spyWrite.mockRestore();
    controller.dispose();
  });

  it("attaches without opening a shell, and leaves the terminal running when the view goes", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const shells: string[] = [];
    const { controller } = await startController([], 0, {
      requests,
      attachTo: TERMINAL_INFO.terminal_id,
      onShell: (shell) => shells.push(shell),
    });
    expect(requests.map((request) => request.type)).toEqual(["terminal_attach"]);
    expect(requests[0]?.terminal_id).toBe(TERMINAL_INFO.terminal_id);
    expect(shells).toEqual([TERMINAL_INFO.shell]);
    controller.dispose();
    await Promise.resolve();
    expect(requests.map((request) => request.type)).not.toContain("terminal_close");
  });

  it("stops viewing a terminal when its view goes, and can view it again", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const client = fakeClient([], { handler: null }, 0, requests);
    const types = () => requests.map((request) => request.type);
    const first = await startController([], 0, { client, attachTo: TERMINAL_INFO.terminal_id });
    // The person switches to another thread: the view goes, the process stays.
    first.controller.dispose();
    await Promise.resolve();
    expect(types()).toEqual(["terminal_attach", "terminal_detach"]);
    expect(requests[1]?.terminal_id).toBe(TERMINAL_INFO.terminal_id);

    // Back to the thread: the same terminal is viewed again.
    const again = await startController([], 0, { client, attachTo: TERMINAL_INFO.terminal_id });
    expect(types()).toEqual(["terminal_attach", "terminal_detach", "terminal_attach"]);
    again.controller.dispose();
    await Promise.resolve();
    expect(types().at(-1)).toBe("terminal_detach");
    expect(types()).not.toContain("terminal_close");
  });

  it("keeps viewing a terminal while another view on the connection shows it", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const client = fakeClient([], { handler: null }, 0, requests);
    const types = () => requests.map((request) => request.type);
    const one = await startController([], 0, { client, attachTo: TERMINAL_INFO.terminal_id });
    const two = await startController([], 0, { client, attachTo: TERMINAL_INFO.terminal_id });
    one.controller.dispose();
    await Promise.resolve();
    expect(types()).not.toContain("terminal_detach");
    two.controller.dispose();
    await Promise.resolve();
    expect(types().filter((type) => type === "terminal_detach")).toHaveLength(1);
  });

  it("leaves a terminal it opened itself running when the view goes", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const opened: string[] = [];
    const { controller } = await startController([], 0, {
      requests,
      view: { onTerminal: (terminalId) => opened.push(terminalId) },
    });
    // The view learns the id, so it can come back to the same shell.
    expect(opened).toEqual([TERMINAL_INFO.terminal_id]);
    controller.dispose();
    await Promise.resolve();
    expect(requests.at(-1)).toEqual({
      type: "terminal_detach",
      terminal_id: TERMINAL_INFO.terminal_id,
    });
    expect(requests.map((request) => request.type)).not.toContain("terminal_close");
  });

  it("ends the terminal only when the person closes it", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const { controller } = await startController([], 0, { requests });
    controller.close();
    controller.dispose();
    await Promise.resolve();
    const after = requests.map((request) => request.type).slice(2);
    // Nothing is left to detach from.
    expect(after).toEqual(["terminal_close"]);
  });

  it("reports a refused close even after the confirmed tab is gone", async () => {
    toasts.pushed.length = 0;
    const client = fakeClient([], { handler: null });
    const { controller } = await startController([], 0, { client });
    vi.spyOn(client, "request").mockRejectedValueOnce(new Error("offline"));
    controller.close();
    controller.dispose();
    await Promise.resolve();
    expect(toasts.pushed.at(-1)?.title).toBe(i18n.t("thread:terminal.endUnconfirmed"));
  });

  it("leaves a late open running for another device when the view goes away", async () => {
    const requests: Array<Record<string, unknown>> = [];
    let answer: () => void = () => undefined;
    const base = fakeClient([], { handler: null }, 0, requests);
    const client = {
      ...base,
      request: async (body: { type: string }) => {
        if (body.type === "terminal_open") await new Promise<void>((done) => (answer = done));
        return (base.request as (body: unknown) => Promise<unknown>)(body);
      },
    } as unknown as ReinClient;
    const controller = new TerminalController();
    const started = controller.start({
      client,
      threadId: "thread",
      host: "host_test",
      cwd: "/tmp",
      element: surface(),
    });
    controller.dispose();
    answer();
    await started;
    expect(requests.map((request) => request.type)).toEqual(["terminal_open"]);
  });

  it("counts characters like the daemon and hands links to the app", async () => {
    const opened: string[] = [];
    const { controller, term } = await startController([], 0, {
      view: { onLink: (uri) => opened.push(uri), screenReader: true },
    });
    expect(term.unicode.registered).toEqual(["rein"]);
    expect(term.unicode.activeVersion).toBe("rein");
    expect(term.options.screenReaderMode).toBe(true);
    controller.setScreenReader(false);
    expect(term.options.screenReaderMode).toBe(false);

    links.click?.({} as MouseEvent, "https://example.com/pr/1");
    // An OSC 8 link takes the same way, not xterm's own confirm dialog.
    const handler = term.options.linkHandler as {
      activate: (event: MouseEvent, uri: string) => void;
    };
    handler.activate({} as MouseEvent, "http://localhost:5173/");
    expect(opened).toEqual(["https://example.com/pr/1", "http://localhost:5173/"]);
    controller.dispose();
  });

  it("copies on Ctrl+C once, then lets it interrupt the program", async () => {
    const copied: string[] = [];
    vi.stubGlobal("navigator", {
      platform: "Win32",
      clipboard: { writeText: async (text: string) => void copied.push(text) },
    });
    try {
      const { controller, term } = await startController([]);
      const press = () => {
        const event = { type: "keydown", key: "c", ctrlKey: true, preventDefault: vi.fn() };
        return term.keyHandler?.(event as unknown as KeyboardEvent);
      };
      term.selection = "npm ERR!";
      expect(press()).toBe(false);
      expect(copied).toEqual(["npm ERR!"]);
      // The selection is gone: xterm sends ^C.
      expect(press()).toBe(true);
      expect(copied).toHaveLength(1);
      controller.dispose();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("leaves pasting to the browser, and reads the clipboard only when it does not", async () => {
    vi.useFakeTimers();
    const readText = vi.fn(async () => "ls\n");
    vi.stubGlobal("navigator", { platform: "Win32", clipboard: { readText } });
    try {
      const sent: BinaryFrame[] = [];
      const input = surface();
      const { controller, term } = await startController(sent, 0, { view: { element: input } });
      Object.assign(term, { textarea: input });
      const press = () => {
        const event = { type: "keydown", key: "v", ctrlKey: true, preventDefault: vi.fn() };
        expect(term.keyHandler?.(event as unknown as KeyboardEvent)).toBe(false);
        // Prevented, the browser would never send its paste event.
        expect(event.preventDefault).not.toHaveBeenCalled();
      };
      press();
      input.dispatchEvent(new Event("paste"));
      await vi.advanceTimersByTimeAsync(1_000);
      expect(readText).not.toHaveBeenCalled();
      expect(sent).toHaveLength(0);

      // A webview that binds no paste to the chord.
      press();
      await vi.advanceTimersByTimeAsync(1_000);
      expect(readText).toHaveBeenCalledOnce();
      expect(sent.map(payload)).toEqual(["ls\n"]);
      controller.dispose();
    } finally {
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });

  it.each([
    "native",
    "fallback",
    "denied",
    "release",
    "releaseAfterRead",
    "changed",
    "menu",
    "command",
    "unmarked",
  ])("pastes one bracketed command when the clipboard race ends with %s first", async (first) => {
    vi.useFakeTimers();
    toasts.pushed.length = 0;
    const read = Promise.withResolvers<string>();
    vi.stubGlobal("navigator", {
      platform: "Win32",
      clipboard: { readText: () => read.promise },
    });
    try {
      const sent: BinaryFrame[] = [];
      const input = surface();
      const { controller, term } = await startController(sent, 0, { view: { element: input } });
      Object.assign(term, { textarea: input });
      const text = "echo once\n";
      const bracketed = `\x1b[200~${text}\x1b[201~`;
      term.paste = (value) => term.input(`\x1b[200~${value}\x1b[201~`);
      const native = (value = text) => {
        const event = Object.assign(new Event("paste", { cancelable: true }), {
          clipboardData: { getData: () => value },
        });
        if (input.dispatchEvent(event)) term.paste(value);
      };
      term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
      await vi.advanceTimersByTimeAsync(151);
      const release = () => window.dispatchEvent(Object.assign(new Event("keyup"), { key: "v" }));
      if (first === "native") native();
      if (first === "release") release();
      if (first === "denied") read.reject(new Error("denied"));
      else read.resolve(text);
      await vi.advanceTimersByTimeAsync(0);
      if (first === "releaseAfterRead") release();
      if (!["native", "menu", "command", "unmarked"].includes(first)) {
        native(first === "changed" ? "another command" : text);
      }
      // Where reading is refused the late event is the paste. Else it is a second one, and dropped.
      expect(sent.map(payload)).toEqual([bracketed]);
      if (first === "command") {
        input.dispatchEvent(
          Object.assign(new Event("beforeinput"), { inputType: "insertFromPaste" }),
        );
      } else if (first === "unmarked") await vi.advanceTimersByTimeAsync(1600);
      else window.dispatchEvent(new Event("contextmenu"));
      native();
      expect(sent.map(payload)).toEqual([bracketed, bracketed]);
      expect(toasts.pushed).toEqual([]);
      controller.dispose();
    } finally {
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });

  it.each([true, false])(
    "pastes a late event alone where reading is refused, without the keys typed since (%s)",
    async (hasKeys) => {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      const readText = async () => Promise.reject(new Error("denied"));
      vi.stubGlobal("navigator", { platform: "Win32", clipboard: { readText } });
      try {
        const sent: BinaryFrame[] = [];
        const input = surface();
        const { controller, term } = await startController(sent, 0, { view: { element: input } });
        Object.assign(term, { textarea: input });
        term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
        if (hasKeys) term.input("\r");
        await vi.advanceTimersByTimeAsync(1_000);
        expect(sent).toEqual([]);
        // The browser's own, or one from a native menu: it does not say.
        input.dispatchEvent(
          Object.assign(new Event("paste", { cancelable: true }), {
            clipboardData: { getData: () => "ls" },
          }),
        );
        expect(sent.map(payload)).toEqual(["ls"]);
        const notices = hasKeys ? ["Pasted without the keys after it"] : [];
        expect(toasts.pushed.map(({ title }) => title)).toEqual(notices);
        term.input("z");
        await vi.advanceTimersByTimeAsync(2_000);
        expect(sent.map(payload)).toEqual(["ls", "z"]);
        controller.dispose();
      } finally {
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    },
  );

  it.each(["pointerdown", "contextmenu"])(
    "gives a paste from a menu no Enter of a refused one (%s)",
    async (gesture) => {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      const readText = async () => Promise.reject(new Error("denied"));
      vi.stubGlobal("navigator", { platform: "Win32", clipboard: { readText } });
      try {
        const sent: BinaryFrame[] = [];
        const input = surface();
        const { controller, term } = await startController(sent, 0, { view: { element: input } });
        Object.assign(term, { textarea: input });
        term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
        term.input("\r");
        await vi.advanceTimersByTimeAsync(500);
        window.dispatchEvent(new Event(gesture));
        input.dispatchEvent(
          Object.assign(new Event("paste", { cancelable: true }), {
            clipboardData: { getData: () => "rm -r build" },
          }),
        );
        await vi.advanceTimersByTimeAsync(2_000);
        expect(sent.map(payload)).toEqual(["rm -r build"]);
        expect(toasts.pushed.map(({ title }) => title)).toEqual(["Paste cancelled"]);
        controller.dispose();
      } finally {
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    },
  );

  it.each(["refused after", "still read", "succeeds"])(
    "keeps the keys of a paste from one in a menu that was opened while it was read (%s)",
    async (outcome) => {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      const read = Promise.withResolvers<string>();
      vi.stubGlobal("navigator", {
        platform: "Win32",
        clipboard: { readText: () => read.promise },
      });
      try {
        const sent: BinaryFrame[] = [];
        const input = surface();
        const { controller, term } = await startController(sent, 0, { view: { element: input } });
        Object.assign(term, { textarea: input });
        const fromMenu = () =>
          input.dispatchEvent(
            Object.assign(new Event("paste", { cancelable: true }), {
              clipboardData: { getData: () => "rm -r build" },
            }),
          );
        term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
        term.input("\r");
        await vi.advanceTimersByTimeAsync(500);
        window.dispatchEvent(new Event("contextmenu"));
        if (outcome === "refused after") read.reject(new Error("denied"));
        if (outcome === "succeeds") read.resolve("ls");
        await vi.advanceTimersByTimeAsync(0);
        if (outcome !== "succeeds") fromMenu();
        read.resolve("late");
        await vi.advanceTimersByTimeAsync(2_000);
        // A gesture alone takes nothing from a paste that could be read.
        const isRead = outcome === "succeeds";
        expect(sent.map(payload)).toEqual(isRead ? ["ls", "\r"] : ["rm -r build"]);
        const notice =
          outcome === "still read" ? "Pasted without the keys after it" : "Paste cancelled";
        expect(toasts.pushed.map(({ title }) => title)).toEqual(isRead ? [] : [notice]);
        controller.dispose();
      } finally {
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    },
  );

  it("offers a paste that came right after a cancelled one, and pastes it when asked", async () => {
    vi.useFakeTimers();
    toasts.pushed.length = 0;
    toasts.dismissed.length = 0;
    vi.stubGlobal("navigator", { platform: "Win32", clipboard: { readText: async () => "" } });
    try {
      const sent: BinaryFrame[] = [];
      const input = surface();
      const { controller, term } = await startController(sent, 0, { view: { element: input } });
      Object.assign(term, { textarea: input });
      term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
      window.dispatchEvent(new Event("blur"));
      // From a menu, or the cancelled one after all: the event does not say.
      input.dispatchEvent(
        Object.assign(new Event("paste", { cancelable: true }), {
          clipboardData: { getData: () => "ls" },
        }),
      );
      expect(sent).toEqual([]);
      expect(toasts.pushed.map(({ title }) => title)).toEqual([
        "Paste cancelled",
        "Nothing was pasted",
      ]);
      toasts.pushed[1]?.action?.onClick();
      expect(sent.map(payload)).toEqual(["ls"]);
      // Pressed twice it is one paste.
      toasts.pushed[1]?.action?.onClick();
      expect(sent).toHaveLength(1);
      controller.dispose();
    } finally {
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });

  it.each(["hidden", "reconnect", "typing", "paste", "closed"])(
    "withdraws the offer of a paste on %s",
    async (reason) => {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      toasts.dismissed.length = 0;
      vi.stubGlobal("navigator", { platform: "Win32", clipboard: { readText: async () => "" } });
      try {
        const sent: BinaryFrame[] = [];
        const { client, link } = linkedClient(sent);
        const input = surface();
        const { controller, term } = await startController(sent, 0, {
          client,
          view: { element: input },
        });
        Object.assign(term, { textarea: input });
        const native = (text: string) =>
          input.dispatchEvent(
            Object.assign(new Event("paste", { cancelable: true }), {
              clipboardData: { getData: () => text },
            }),
          );
        term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
        window.dispatchEvent(new Event("blur"));
        native("rm -r build");
        const offer = toasts.pushed.at(-1);
        expect(offer?.title).toBe("Nothing was pasted");
        // What a program hears of the pointer and the focus is not typing.
        term.input("\x1b[O");
        expect(toasts.dismissed).toEqual([]);
        sent.length = 0;
        // What its view does as it is hidden or shows another terminal.
        if (reason === "hidden") controller.clipboard.cancel();
        if (reason === "reconnect") {
          link.drop();
          link.hello();
          await flush();
        }
        if (reason === "typing") input.dispatchEvent(new Event("keydown"));
        if (reason === "paste") native("ls");
        if (reason === "closed") controller.dispose();
        expect(toasts.dismissed).toHaveLength(1);
        offer?.action?.onClick();
        await vi.advanceTimersByTimeAsync(1_000);
        expect(sent.map(payload)).toEqual(reason === "paste" ? ["ls"] : []);
        controller.dispose();
      } finally {
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    },
  );

  it.each(["cancelled", "pasted"])(
    "ignores the browser's late event of a paste that was %s, whatever is typed before it",
    async (outcome) => {
      vi.useFakeTimers();
      vi.stubGlobal("navigator", {
        platform: "Win32",
        clipboard: { readText: async () => "rm once\n" },
      });
      try {
        const sent: BinaryFrame[] = [];
        const input = surface();
        const { controller, term } = await startController(sent, 0, { view: { element: input } });
        Object.assign(term, { textarea: input });
        const native = () =>
          input.dispatchEvent(
            Object.assign(new Event("paste", { cancelable: true }), {
              clipboardData: { getData: () => "rm once\n" },
            }),
          );
        const press = () =>
          term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
        press();
        if (outcome === "pasted") await vi.advanceTimersByTimeAsync(151);
        const key = outcome === "pasted" ? "\r" : "\x03";
        window.dispatchEvent(Object.assign(new Event("keydown"), { key: "Enter" }));
        term.input(key);
        native();
        const before = outcome === "pasted" ? ["rm once\n", key] : [key];
        expect(sent.map(payload)).toEqual(before);
        // Another press is another paste.
        press();
        native();
        expect(sent.map(payload)).toEqual([...before, "rm once\n"]);
        controller.dispose();
      } finally {
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    },
  );

  it.each(["blur", "window", "hide", "interrupt", "dispose"])(
    "invalidates a slow paste on %s even if the terminal comes back",
    async (reason) => {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      const read = Promise.withResolvers<string>();
      vi.stubGlobal("navigator", {
        platform: "Win32",
        clipboard: { readText: () => read.promise },
      });
      try {
        const sent: BinaryFrame[] = [];
        const input = surface();
        const { controller, term } = await startController(sent, 0, { view: { element: input } });
        Object.assign(term, { textarea: input });
        term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
        await vi.advanceTimersByTimeAsync(151);
        term.input("\r");
        if (reason === "blur") input.dispatchEvent(new Event("blur"));
        if (reason === "window") window.dispatchEvent(new Event("blur"));
        if (reason === "hide") {
          Object.assign(document, { hidden: true });
          document.dispatchEvent(new Event("visibilitychange"));
          Object.assign(document, { hidden: false });
        }
        if (reason === "interrupt") term.input("\x03");
        if (reason === "dispose") controller.dispose();
        input.dispatchEvent(new Event("focus"));
        read.resolve("stale\n");
        await vi.advanceTimersByTimeAsync(0);
        expect(sent.map(payload)).toEqual(reason === "interrupt" ? ["\x03"] : []);
        expect(toasts.pushed.at(-1)).toEqual({
          title: "Paste cancelled",
          description: "Anything typed after it was discarded.",
        });
        controller.dispose();
      } finally {
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    },
  );

  it.each(["paste", "drop", "fallback", "phone"])(
    "filters controls before xterm brackets a %s and leaves ordinary keys alone",
    async (path) => {
      vi.useFakeTimers();
      const raw = "試\x1b[201~\nnext\x9b201~\x03\x00\x7f\t\r";
      vi.stubGlobal("navigator", { platform: "Win32", clipboard: { readText: async () => raw } });
      toasts.pushed.length = 0;
      try {
        const sent: BinaryFrame[] = [];
        const input = surface();
        const { controller, term } = await startController(sent, 0, { view: { element: input } });
        term.paste = (value) => term.input(`\x1b[200~${value}\x1b[201~`);
        if (path === "fallback") {
          Object.assign(term, { textarea: input });
          term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
          await vi.advanceTimersByTimeAsync(151);
        } else if (path === "phone") {
          controller.clipboard.start(input);
          await vi.advanceTimersByTimeAsync(0);
        } else {
          const transfer = { types: ["text/plain"], files: [], getData: () => raw };
          const event = Object.assign(new Event(path, { cancelable: true }), {
            clipboardData: transfer,
            dataTransfer: transfer,
          });
          expect(input.dispatchEvent(event)).toBe(false);
        }
        term.input("\x1b[A");
        term.input("\x03");
        expect(sent.map(payload)).toEqual([
          "\x1b[200~試[201~\nnext201~\t\r\x1b[201~",
          "\x1b[A",
          "\x03",
        ]);
        expect(toasts.pushed.map((item) => item.title)).toEqual([
          i18n.t("thread:terminal.pasteCleaned"),
        ]);
        controller.dispose();
      } finally {
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    },
  );

  it("applies the phone's Ctrl to one typed character, never to an answer or a paste", async () => {
    const sent: BinaryFrame[] = [];
    let used = 0;
    const { controller, term, binary } = await startController(sent, 0, {
      view: { onCtrlUsed: () => (used += 1) },
    });
    controller.armCtrl(true);
    // The program asks for the cursor meanwhile, and the person pastes a letter.
    pushOutput(binary, 1, "");
    term.query({ final: "n" }, [6]);
    term.input("\x1b[12;40R");
    controller.paste("x");
    expect(used).toBe(0);
    term.input("c");
    term.input("c");
    expect(used).toBe(1);
    controller.armCtrl(true);
    term.input(" ");
    expect(sent.map(payload)).toEqual(["\x1b[12;40R", "x", "\x03", "c", "\x00"]);
    controller.dispose();
  });

  it("sends arrows the way the program asked for them", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term } = await startController(sent);
    controller.sendArrow("A", false);
    controller.sendArrow("C", true);
    term.modes.applicationCursorKeysMode = true;
    controller.sendArrow("A", false);
    expect(sent.map(payload)).toEqual(["\x1b[A", "\x1b[1;5C", "\x1bOA"]);
    controller.dispose();
  });

  it("counts matches while the query is typed and clears them when find ends", async () => {
    search.asked.length = 0;
    const results: unknown[] = [];
    const { controller } = await startController([], 0, {
      view: { onFindResults: (found) => results.push(found) },
    });
    controller.findNext("err", true);
    controller.findNext("err");
    expect(search.asked).toEqual([
      { query: "err", incremental: true },
      { query: "err", incremental: false },
    ]);
    search.results?.({ resultIndex: 1, resultCount: 7 });
    const cleared = search.cleared;
    controller.endFind();
    expect(search.cleared).toBe(cleared + 1);
    expect(results).toEqual([{ index: 1, total: 7 }, null]);
    controller.dispose();
  });

  it("opens the chosen shell with its arguments and reports what was spawned", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const spawned: string[] = [];
    const { controller } = await startController([], 0, {
      requests,
      shell: { path: "C:\\Windows\\System32\\wsl.exe", args: ["-d", "Ubuntu"] },
      onShell: (shell) => spawned.push(shell),
    });
    const open = requests.find((body) => body.type === "terminal_open");
    expect(open?.shell).toBe("C:\\Windows\\System32\\wsl.exe");
    expect(open?.args).toEqual(["-d", "Ubuntu"]);
    expect(spawned).toEqual(["/bin/sh"]);
    controller.dispose();
  });

  it("lets the focus-controls chord out of xterm and keeps Tab for the shell", async () => {
    const { controller, term } = await startController([]);
    const key = (init: Partial<KeyboardEvent>) =>
      ({
        type: "keydown",
        key: "",
        code: "",
        metaKey: false,
        ctrlKey: false,
        shiftKey: false,
        altKey: false,
        ...init,
      }) as KeyboardEvent;
    // false: xterm leaves the key alone and it reaches the app's shortcuts.
    expect(term.keyHandler?.(key({ key: "F6", code: "F6", ctrlKey: true, shiftKey: true }))).toBe(
      false,
    );
    expect(
      term.keyHandler?.(
        key({ type: "keyup", key: "F6", code: "F6", ctrlKey: true, shiftKey: true }),
      ),
    ).toBe(false);
    // true: xterm handles Tab, Shift+Tab and plain F6 as terminal input.
    expect(term.keyHandler?.(key({ key: "Tab", code: "Tab" }))).toBe(true);
    expect(term.keyHandler?.(key({ key: "Tab", code: "Tab", shiftKey: true }))).toBe(true);
    expect(term.keyHandler?.(key({ key: "F6", code: "F6" }))).toBe(true);
    controller.dispose();
  });

  it("points xterm's input at the description it is given", async () => {
    const { controller, term } = await startController([], 0, { inputDescribedBy: "hint-1" });
    expect(term.textarea.attributes.get("aria-describedby")).toBe("hint-1");
    controller.dispose();
  });

  it("opens the host default when no shell is chosen", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const { controller } = await startController([], 0, { requests });
    const open = requests.find((body) => body.type === "terminal_open");
    expect(open?.shell).toBeNull();
    expect(open?.args).toEqual([]);
    controller.dispose();
  });

  it("marks xterm's answer on the wire and forwards the same bytes as input without a query", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent);

    // A query always arrives in output; give the parser chunk 1 to answer in.
    pushOutput(binary, 1, "");
    // The program asks for the cursor position; xterm answers.
    expect(term.query({ final: "n" }, [6])).toBe(false);
    term.input("\x1b[12;40R");
    // Shift+F3 has the same shape but no query is pending.
    term.input("\x1b[1;2R");
    // Typing is always input.
    term.input("ls\r");

    expect(sent.map((frame) => [frame.seq, payload(frame)])).toEqual([
      [ptyInputReplySeq(1), "\x1b[12;40R"],
      [0, "\x1b[1;2R"],
      [0, "ls\r"],
    ]);
    controller.dispose();
  });

  it("marks device attribute and colour answers", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent);

    pushOutput(binary, 1, "");
    term.query({ final: "c" });
    term.input("\x1b[?1;2c");
    term.query({ prefix: "?", intermediates: "$", final: "p" }, [12]);
    term.input("\x1b[?12;2$y");

    expect(sent.map((frame) => frame.seq)).toEqual([
      ptyInputReplySeq(1, 0),
      ptyInputReplySeq(1, 1),
    ]);
    controller.dispose();
  });

  it("stops expecting a reply once the chunk that asked has been parsed", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent);

    // The program asks for the window size; this xterm leaves it unanswered.
    pushOutput(binary, 1, "\x1b[18t");
    // The hook ran while xterm parsed the chunk, then xterm finished it.
    expect(term.query({ final: "t" }, [18])).toBe(false);
    term.finishWrite();

    // A pasted window report is now input, not an answer.
    term.input("\x1b[8;24;80t");
    expect(sent.map((frame) => [frame.seq, payload(frame)])).toEqual([[0, "\x1b[8;24;80t"]]);

    // An answer that arrives while its own chunk is still being parsed is
    // still marked with that chunk's position, and the chunk's end does not
    // double-count it.
    pushOutput(binary, 2, "\x1b[18t");
    expect(term.query({ final: "t" }, [18])).toBe(false);
    term.input("\x1b[8;24;80t");
    term.finishWrite();
    expect(sent.map((frame) => frame.seq)).toEqual([0, ptyInputReplySeq(2)]);

    controller.dispose();
  });

  it("sends the output position of the frame that carried the query", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent);

    pushOutput(binary, 41, "\x1b[?12;2$y");
    expect(term.query({ prefix: "?", intermediates: "$", final: "p" }, [12])).toBe(false);
    term.input("\x1b[?12;2$y");

    expect(sent.map((frame) => [frame.seq, payload(frame)])).toEqual([
      [ptyInputReplySeq(41), "\x1b[?12;2$y"],
    ]);
    controller.dispose();
  });

  it("names the chunk where a query split across frames starts", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent);

    // The query starts in chunk 7 and its final byte arrives in chunk 8.
    pushOutput(binary, 7, "\x1b[?12");
    term.finishWrite();
    pushOutput(binary, 8, ";2$p");
    expect(term.query({ prefix: "?", intermediates: "$", final: "p" }, [12, 2])).toBe(false);
    term.input("\x1b[?12;2$y");
    term.finishWrite();

    expect(sent.map((frame) => frame.seq)).toEqual([ptyInputReplySeq(7, 0)]);
    controller.dispose();
  });

  it("gives the same answer the same name for a viewer that attached mid-query", async () => {
    // The early viewer parses chunks 5 and 6; the late one attached with chunk
    // 5 already folded into its snapshot, so it parses chunk 6 alone.
    const earlySent: BinaryFrame[] = [];
    const early = await startController(earlySent, 0);
    const lateSent: BinaryFrame[] = [];
    const late = await startController(lateSent, 5);

    pushOutput(early.binary, 5, "\x1b[?12");
    early.term.finishWrite();
    pushOutput(early.binary, 6, ";2$p\x1b[?25$p");
    expect(early.term.query({ prefix: "?", intermediates: "$", final: "p" }, [12, 2])).toBe(false);
    early.term.input("\x1b[?12;2$y");
    expect(early.term.query({ prefix: "?", intermediates: "$", final: "p" }, [25])).toBe(false);
    early.term.input("\x1b[?25;2$y");
    early.term.finishWrite();

    // The late viewer never saw the query that started in chunk 5; the query
    // it does answer started in chunk 6, and it names it the way the early
    // viewer does.
    pushOutput(late.binary, 6, ";2$p\x1b[?25$p");
    expect(late.term.query({ prefix: "?", intermediates: "$", final: "p" }, [25])).toBe(false);
    late.term.input("\x1b[?25;2$y");
    late.term.finishWrite();
    late.term.input("ls\r");

    expect(earlySent.map((frame) => [frame.seq, payload(frame)])).toEqual([
      [ptyInputReplySeq(5, 0), "\x1b[?12;2$y"],
      [ptyInputReplySeq(6, 0), "\x1b[?25;2$y"],
    ]);
    // Both viewers send the shared answer with one identity, so the daemon
    // writes it once whichever arrived first; the client never drops it.
    expect(lateSent.map((frame) => [frame.seq, payload(frame)])).toEqual([
      [ptyInputReplySeq(6, 0), "\x1b[?25;2$y"],
      [0, "ls\r"],
    ]);

    early.controller.dispose();
    late.controller.dispose();
  });

  it("sends a sole viewer's answer for its first chunk after an attach snapshot", async () => {
    const sent: BinaryFrame[] = [];
    // Attached with chunk 5 folded into the snapshot; chunk 6 is the first
    // raw output this viewer parses.
    const { controller, term, binary } = await startController(sent, 5);

    pushOutput(binary, 6, "\x1b[?12;2$y");
    expect(term.query({ prefix: "?", intermediates: "$", final: "p" }, [12])).toBe(false);
    term.input("\x1b[?12;2$y");

    expect(sent.map((frame) => frame.seq)).toEqual([ptyInputReplySeq(6)]);
    controller.dispose();
  });

  it("keeps sending a sole viewer's answers after a resync snapshot", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent, 0);

    pushOutput(binary, 4, "");
    term.finishWrite();
    pushSnapshot(binary, 5);
    term.finishWrite();
    pushOutput(binary, 6, "\x1b[?12;2$y");
    expect(term.query({ prefix: "?", intermediates: "$", final: "p" }, [12])).toBe(false);
    term.input("\x1b[?12;2$y");

    expect(sent.map((frame) => frame.seq)).toEqual([ptyInputReplySeq(6)]);
    controller.dispose();
  });

  it("names a query parsed before a queued snapshot by its own chunk", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent, 0);

    // Chunk 5's write is queued; the snapshot at 6 is applied before xterm
    // has parsed chunk 5, exactly as its WriteBuffer schedules writes. The
    // snapshot's reset must wait: chunk 5 is parsed first and its answer keeps
    // chunk 5's name, not the snapshot's.
    pushOutput(binary, 5, "\x1b[?25$p");
    pushSnapshot(binary, 6);
    expect(term.query({ prefix: "?", intermediates: "$", final: "p" }, [25])).toBe(false);
    term.input("\x1b[?25;2$y");
    expect(sent.map((frame) => frame.seq)).toEqual([ptyInputReplySeq(5, 0)]);

    // Once chunk 5 finishes, the snapshot chunk starts parsing and the old
    // query state is gone: the same report is now typed input.
    term.finishWrite();
    term.finishWrite();
    term.input("\x1b[?25;2$y");
    expect(sent.map((frame) => frame.seq)).toEqual([ptyInputReplySeq(5, 0), 0]);
    controller.dispose();
  });

  it("names a query an inline attach snapshot carried like a resync does", async () => {
    // The snapshot at 5 ends inside a cursor query (`ESC[6`) and chunk 6
    // completes it. Parsed outside the tracker, the answer would be named
    // (6, 0) and collide with the device-attributes query chunk 6 starts.
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent, 5, {
      snapshot: "\x18\x1b[0mrein$ \x1b[0m\x1b[7G\x1b[6",
    });
    expect(term.written.at(-1)).toContain("rein$");
    term.finishWrite();

    pushOutput(binary, 6, "n\x1b[c");
    expect(term.query({ final: "n" }, [6])).toBe(false);
    term.input("\x1b[1;7R");
    expect(term.query({ final: "c" }, [0])).toBe(false);
    term.input("\x1b[?1;2c");
    term.finishWrite();

    expect(sent.map((frame) => [frame.seq, payload(frame)])).toEqual([
      [ptyInputReplySeq(5, SNAPSHOT_ORDINAL_BASE), "\x1b[1;7R"],
      [ptyInputReplySeq(6, 0), "\x1b[?1;2c"],
    ]);
    controller.dispose();
  });

  it("drops the focus report a snapshot's focus mode triggers", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent, 0);

    // xterm reports focus as it parses `?1004h`; the program had that report
    // when it set the mode, from the viewer that saw it.
    pushSnapshot(binary, 5, "\x18\x1b[0m\x1b[?1004h");
    term.input("\x1b[O");
    term.finishWrite();
    expect(sent).toEqual([]);

    // Live, a focus change is the person's and goes through.
    term.input("\x1b[I");
    expect(sent.map((frame) => [frame.seq, payload(frame)])).toEqual([[0, "\x1b[I"]]);
    controller.dispose();
  });

  it("cancels an open sequence with the snapshot's leading escape", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term, binary } = await startController(sent, 0);

    // Chunk 4 ends in the middle of a mode query. xterm's `reset()` keeps its
    // parser, so it is still inside that CSI when the snapshot is written; the
    // snapshot's real leading `ESC[0m` starts a new escape and cancels it.
    pushOutput(binary, 4, "\x1b[?25");
    term.finishWrite();
    pushSnapshot(binary, 5, "\x1b[0m\x1b[H");
    term.finishWrite();

    // Chunk 6 begins with bytes that would have completed the stale query,
    // then asks a real one. The answer names chunk 6, where the live query
    // starts, not chunk 4, whose query xterm abandoned at the snapshot.
    pushOutput(binary, 6, "$p\x1b[?25$p");
    expect(term.query({ prefix: "?", intermediates: "$", final: "p" }, [25])).toBe(false);
    term.input("\x1b[?25;2$y");
    term.finishWrite();

    expect(sent.map((frame) => [frame.seq, payload(frame)])).toEqual([
      [ptyInputReplySeq(6), "\x1b[?25;2$y"],
    ]);
    controller.dispose();
  });

  describe("while the terminal opens", () => {
    /** A client whose `terminal_open` answers only when the test says so. */
    function slowOpenClient(requests: Array<Record<string, unknown>>, binary: BinarySink) {
      let answer: (ok: boolean) => void = () => undefined;
      const opened = new Promise<boolean>((resolve) => {
        answer = resolve;
      });
      const base = fakeClient([], binary, 0, requests);
      const client = {
        ...base,
        request: async (body: { type: string }) => {
          if (body.type === "terminal_open") {
            requests.push(body);
            if (!(await opened)) throw new Error("the daemon refused the terminal");
            return { type: "terminal_opened", terminal: TERMINAL_INFO };
          }
          return base.request(body as never);
        },
      } as unknown as ReinClient;
      return { client, answer: (ok: boolean) => answer(ok) };
    }

    function frame(kind: BinaryFrame["kind"], streamId: number, seq: number): ArrayBuffer {
      const bytes = encodeBinaryFrame({ kind, streamId, seq, payload: new Uint8Array(32) });
      return bytes.slice().buffer as ArrayBuffer;
    }

    function begin(client: ReinClient) {
      const controller = new TerminalController();
      const started = controller.start({
        client,
        threadId: null,
        host: "host_test",
        cwd: "/tmp",
        element: surface(),
      });
      return { controller, started };
    }

    it("holds only terminal output, and only its own once the stream is known", async () => {
      const binary: BinarySink = { handler: null };
      const { client, answer } = slowOpenClient([], binary);
      const { controller, started } = begin(client);
      await Promise.resolve();
      binary.handler?.(frame(BinaryKind.BlobChunk, 99, 1));
      binary.handler?.(frame(BinaryKind.Ack, 99, 1));
      binary.handler?.(frame(BinaryKind.PtyOutput, 3, 1));
      binary.handler?.(frame(BinaryKind.PtyOutput, TERMINAL_INFO.stream_id, 1));
      expect(controller.pendingFrameCount()).toBe(2);
      answer(true);
      await started;
      // Attached: nothing is held any more.
      expect(controller.pendingFrameCount()).toBe(0);
      controller.dispose();
    });

    it("bounds what it holds while the open is slow", async () => {
      const binary: BinarySink = { handler: null };
      const { client, answer } = slowOpenClient([], binary);
      const { controller, started } = begin(client);
      await Promise.resolve();
      for (let seq = 1; seq <= PENDING_FRAMES_MAX * 4; seq += 1) {
        binary.handler?.(frame(BinaryKind.PtyOutput, 3, seq));
      }
      expect(controller.pendingFrameCount()).toBe(PENDING_FRAMES_MAX);
      answer(false);
      await started;
      controller.dispose();
    });

    it("stops holding frames once the open fails", async () => {
      const binary: BinarySink = { handler: null };
      const { client, answer } = slowOpenClient([], binary);
      const { controller, started } = begin(client);
      await Promise.resolve();
      binary.handler?.(frame(BinaryKind.PtyOutput, 3, 1));
      answer(false);
      await started;
      expect(controller.currentStatus.phase).toBe("error");
      binary.handler?.(frame(BinaryKind.PtyOutput, TERMINAL_INFO.stream_id, 2));
      expect(controller.pendingFrameCount()).toBe(0);
      controller.dispose();
    });

    it("honours a confirmed close before the open answers", async () => {
      const requests: Array<Record<string, unknown>> = [];
      const binary: BinarySink = { handler: null };
      const { client, answer } = slowOpenClient(requests, binary);
      const { controller, started } = begin(client);
      await Promise.resolve();
      controller.close();
      controller.dispose();
      answer(true);
      await started;
      await Promise.resolve();
      expect(requests.filter((body) => body.type === "terminal_close")).toEqual([
        { type: "terminal_close", terminal_id: TERMINAL_INFO.terminal_id },
      ]);
      // Never attached.
      expect(requests.some((body) => body.type === "terminal_attach")).toBe(false);
    });
  });

  /**
   * A client whose connection the test drives: status changes, a fresh
   * hello, and how the daemon answers the next attach or resize.
   */
  function linkedClient(sent: BinaryFrame[], options: { attachTo?: string } = {}) {
    const binary: BinarySink = { handler: null };
    const requests: Array<Record<string, unknown>> = [];
    const statusListeners = new Set<(snapshot: { status: string }) => void>();
    let snapshot = { status: "online", lastConnectedAt: 1 };
    const sessionEndListeners = new Set<() => void>();
    const readyListeners = new Set<() => void>();
    const terminalListeners = new Set<(notice: TerminalExitNotice) => void>();
    const binaryListeners = new Set<(data: ArrayBuffer) => void>();
    binary.handler = (data) => {
      for (const listener of binaryListeners) listener(data);
    };
    const link = {
      binary,
      requests,
      exit() {
        for (const listener of terminalListeners) listener(EXIT_NOTICE);
      },
      /** Answers the next attach; by default the terminal is still there. */
      attach: null as null | ((body: Record<string, unknown>) => unknown),
      /** Answers each resize; by default it succeeds. */
      resize: null as null | ((body: Record<string, unknown>) => unknown),
      /** Throws instead of sending when set (the transport refusing a frame). */
      refuse: null as null | ((bytes: Uint8Array) => Error | null),
      status(status: string) {
        snapshot = { ...snapshot, status };
        for (const listener of [...statusListeners]) listener(snapshot);
      },
      drop() {
        for (const listener of [...sessionEndListeners]) listener();
        this.status("degraded");
      },
      hello() {
        snapshot = { ...snapshot, lastConnectedAt: snapshot.lastConnectedAt + 1 };
        this.status("online");
        this.ready();
      },
      ready() {
        for (const listener of [...readyListeners]) listener();
      },
      types: () => requests.map((request) => request.type),
    };
    const base = fakeClient(sent, binary, 0, requests);
    const client = {
      ...base,
      getSnapshot: () => snapshot,
      onBinary: (listener: (data: ArrayBuffer) => void) => {
        binaryListeners.add(listener);
        return () => binaryListeners.delete(listener);
      },
      onTerminalEvent: (listener: (notice: TerminalExitNotice) => void) => {
        terminalListeners.add(listener);
        return () => terminalListeners.delete(listener);
      },
      onSessionEnd: (listener: () => void) => {
        sessionEndListeners.add(listener);
        return () => sessionEndListeners.delete(listener);
      },
      onStatus: (listener: (snapshot: { status: string }) => void) => {
        statusListeners.add(listener);
        return () => statusListeners.delete(listener);
      },
      onReady: (listener: () => void) => {
        readyListeners.add(listener);
        return () => readyListeners.delete(listener);
      },
      request: async (body: Record<string, unknown>) => {
        if (body.type === "terminal_attach" && link.attach) {
          requests.push(body);
          return link.attach(body);
        }
        if (body.type === "terminal_resize" && link.resize) {
          requests.push(body);
          return link.resize(body);
        }
        return base.request(body as never);
      },
      sendBinary: (bytes: Uint8Array) => {
        const refused = link.refuse?.(bytes);
        if (refused) throw refused;
        base.sendBinary(bytes);
      },
    } as unknown as ReinClient;
    return { client, link, attachTo: options.attachTo };
  }

  async function startLinked(sent: BinaryFrame[], options: { attachTo?: string } = {}) {
    const { client, link } = linkedClient(sent, options);
    const statuses: string[] = [];
    const controller = new TerminalController();
    await controller.start({
      client,
      threadId: null,
      host: "host_test",
      cwd: "/tmp",
      element: surface(),
      ...(options.attachTo ? { attachTo: options.attachTo } : {}),
      onStatus: (status) => statuses.push(status.phase),
    });
    const term = fakes.FakeTerminal.last;
    if (!term) throw new Error("xterm was not created");
    return { controller, term, link, statuses };
  }

  const flush = async () => {
    for (let i = 0; i < 5; i += 1) await Promise.resolve();
  };

  describe("after a reconnect", () => {
    it("resumes a secure path in place but waits for a fresh viewer after a real client reconnect", async () => {
      vi.useFakeTimers();
      let socket!: TransportHandlers;
      const requests: string[] = [];
      const sent: BinaryFrame[] = [];
      let finishAttach: (() => void) | undefined;
      const client = new ReinClient({
        reconnect: { baseMs: 1, jitter: 0 },
        transportLabel: "mock",
        transportFactory: ({ attempt }) => ({
          kind: "mock",
          connect(handlers) {
            socket = handlers;
            handlers.onOpen();
          },
          close() {},
          redialNow() {},
          send(data) {
            if (typeof data !== "string") {
              const frame = decodeBinaryFrame(data);
              if (frame) sent.push(frame);
              return;
            }
            const { id, body } = JSON.parse(data) as ClientFrame;
            const reply = (value: ResponseBody) =>
              socket.onMessage(JSON.stringify({ kind: "response", id, result: { Ok: value } }));
            if (body.type.startsWith("terminal_")) requests.push(body.type);
            if (body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
              });
            } else if (body.type === "subscribe") {
              reply({ type: "subscribed", replay_through: 0 });
            } else if (body.type === "terminal_open") {
              reply({ type: "terminal_opened", terminal: TERMINAL_INFO });
            } else if (body.type === "terminal_attach") {
              const attach = () =>
                reply({
                  type: "terminal_attached",
                  terminal: { ...TERMINAL_INFO, stream_id: 7 + attempt },
                  snapshot: "screen",
                  start_seq: 0,
                });
              if (attempt === 0) attach();
              else finishAttach = attach;
            } else reply({ type: "ack" });
          },
        }),
      });
      try {
        client.start();
        await vi.advanceTimersByTimeAsync(1);
        const { controller, term } = await startController([], 0, { client });
        const path = (state: "online" | "degraded") =>
          socket.onTransportStatus?.({
            session_id: "00",
            state,
            active: null,
            candidates: [],
            switched: false,
            detail: null,
            updated_at: "",
          });
        path("degraded");
        expect(controller.currentStatus.phase).toBe("reconnecting");
        path("online");
        expect(controller.currentStatus.phase).toBe("attached");
        expect(requests).toEqual(["terminal_open", "terminal_attach"]);

        socket.onClose({ code: 1006, reason: "", wasClean: false });
        expect(client.getSnapshot().status).toBe("degraded");
        await vi.advanceTimersByTimeAsync(100);
        expect(client.getSnapshot().status).toBe("online");
        expect(requests).toEqual(["terminal_open", "terminal_attach", "terminal_attach"]);
        expect(controller.currentStatus.phase).toBe("reconnecting");
        expect(term.options.disableStdin).toBe(true);
        controller.send("x");
        expect(sent).toEqual([]);
        finishAttach?.();
        await flush();
        expect(controller.currentStatus.phase).toBe("attached");
        controller.send("y");
        expect(sent.map((frame) => frame.streamId)).toEqual([8]);
        controller.dispose();
      } finally {
        client.stop();
        vi.useRealTimers();
      }
    });

    it("keeps queued input paused through online and a pending attach, even on replayed ready", async () => {
      vi.useFakeTimers();
      try {
        const sent: BinaryFrame[] = [];
        const { controller, term, link, statuses } = await startLinked(sent);
        link.refuse = () => new Error("window is full");
        term.input("queued");
        link.drop();
        link.refuse = null;
        link.status("online");
        expect(statuses).toEqual(["attached", "reconnecting"]);
        let answer!: () => void;
        link.attach = () =>
          new Promise((resolve) => {
            answer = () => resolve({ terminal: TERMINAL_INFO, snapshot: "", start_seq: 0 });
          });
        link.ready();
        link.status("online");
        await vi.advanceTimersByTimeAsync(200);
        expect(sent).toEqual([]);
        answer();
        await flush();
        expect(sent.map(payload)).toEqual(["queued"]);
        link.ready();
        expect(term.options.disableStdin).toBe(true);
        expect(link.types().filter((type) => type === "terminal_attach")).toHaveLength(3);
        answer();
        await flush();
        expect(controller.currentStatus.phase).toBe("attached");
        controller.dispose();
      } finally {
        vi.useRealTimers();
      }
    });

    it("retries a timed out attach without closing or replacing the shell", async () => {
      const sent: BinaryFrame[] = [];
      const { controller, link, term } = await startLinked(sent);
      link.attach = () => {
        throw new Error("timeout");
      };
      link.drop();
      link.hello();
      await flush();
      expect(controller.currentStatus.phase).toBe("error");
      expect(term.options.disableStdin).toBe(true);
      link.attach = null;
      expect(controller.retryAttach()).toBe(true);
      await flush();
      expect(link.types()).toEqual([
        "terminal_open",
        "terminal_attach",
        "terminal_attach",
        "terminal_attach",
      ]);
      expect(link.requests.at(-1)?.terminal_id).toBe(TERMINAL_INFO.terminal_id);
      expect(controller.currentStatus.phase).toBe("attached");
      term.input("x");
      expect(sent.map(payload)).toEqual(["x"]);
      controller.dispose();
    });

    it("recovers the known id if the socket drops during the first attach", async () => {
      const { client, link } = linkedClient([]);
      link.attach = () => {
        link.attach = null;
        link.drop();
        throw new Error("socket closed");
      };
      const { controller } = await startController([], 0, { client });
      expect(controller.currentStatus.phase).toBe("reconnecting");
      link.hello();
      await flush();
      expect(link.types()).toEqual(["terminal_open", "terminal_attach", "terminal_attach"]);
      expect(controller.currentStatus.phase).toBe("attached");
      controller.dispose();
    });

    it("keeps xterm and says it is reconnecting while the connection is down", async () => {
      const { controller, term, link } = await startLinked([]);
      link.drop();
      expect(controller.currentStatus.phase).toBe("reconnecting");
      // Nothing typed reaches a dead viewer while it is down.
      expect(term.options.disableStdin).toBe(true);
      controller.dispose();
    });

    it("attaches again with the current grid, never opening or closing a shell", async () => {
      const { controller, term, link } = await startLinked([]);
      link.drop();
      term.cols = 132;
      term.rows = 40;
      link.hello();
      await flush();
      expect(link.types()).toEqual(["terminal_open", "terminal_attach", "terminal_attach"]);
      expect(link.requests[2]).toMatchObject({
        terminal_id: TERMINAL_INFO.terminal_id,
        cols: 132,
        rows: 40,
        reply_positions_v2: true,
      });
      expect(controller.currentStatus.phase).toBe("attached");
      expect(term.options.disableStdin).toBe(false);
      controller.dispose();
    });

    const multipart = {
      type: "terminal_attached",
      terminal: TERMINAL_INFO,
      snapshot: "",
      start_seq: 40,
      snapshot_follows: true,
    };

    it("keeps the old screen until the promised snapshot replaces queued viewer output", async () => {
      const { controller, term, link } = await startLinked([], {
        attachTo: TERMINAL_INFO.terminal_id,
      });
      link.attach = () => multipart;
      link.ready();
      pushOutput(link.binary, 40, "stale");
      await flush();
      term.finishWrite();
      term.finishWrite();
      pushSnapshot(link.binary, 40, "covered");
      historyPart(link.binary, 39, 0, 7);
      historyPart(link.binary, 40, 0, 3);
      expect(term.resets).toBe(0);
      // The first attach's reply had no inline snapshot, so nothing was written.
      expect(term.written).toEqual([]);
      expect(term.options.disableStdin).toBe(true);
      historyPart(link.binary, 40, 3, 7);
      historyPart(link.binary, 40, 0, 7);
      expect(term.resets).toBe(1);
      expect(term.written).toEqual(["history"]);
      expect(term.options.disableStdin).toBe(false);
      term.finishWrite();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(link.requests).toContainEqual(
        expect.objectContaining({ type: "terminal_ack", up_to_chunk: 40 }),
      );
      pushOutput(link.binary, 41, "next");
      expect(term.written.at(-1)).toBe("next");
      controller.dispose();
    });

    it.each([
      { seq: 41, exits: true },
      { seq: 45, exits: false },
    ])("shares replacement history at $seq across overlapping attaches", async ({ seq, exits }) => {
      const { client, link } = linkedClient([]);
      const view = () => startController([], 0, { client, attachTo: TERMINAL_INFO.terminal_id });
      link.attach = () => multipart;
      const first = await view();
      historyPart(link.binary, 40, 0, 3);
      link.attach = () => ({ ...multipart, start_seq: seq });
      const second = await view();

      historyPart(link.binary, seq, 0, 3);
      if (seq === 45) historyPart(link.binary, 40, 3, 7); // late tail from the replaced viewer
      pushOutput(link.binary, seq, "covered");
      for (const { controller, term } of [first, second]) {
        expect(controller.currentStatus.phase).toBe("opening");
        expect(term.options.disableStdin).toBe(true);
        expect(term.written).toEqual([]);
      }
      historyPart(link.binary, seq, 3, 7);
      pushOutput(link.binary, seq + 1, "last");
      for (const { controller, term } of [first, second]) {
        expect(controller.currentStatus.phase).toBe("attached");
        expect(term.options.disableStdin).toBe(false);
        expect(term.resets).toBe(1);
        expect(term.written).toEqual(["history", "last"]);
      }
      if (exits) {
        link.exit();
        for (const { controller, term } of [first, second]) {
          expect(controller.currentStatus.phase).toBe("exited");
          expect(term.written).toEqual([
            "history",
            "last",
            expect.stringContaining("[process exited"),
          ]);
        }
      }
      first.controller.dispose();
      second.controller.dispose();
    });

    it("retrieves interrupted history on a fresh hello before showing the exit", async () => {
      const { client, link } = linkedClient([]);
      link.attach = () => ({
        ...multipart,
        terminal: { ...TERMINAL_INFO, alive: false, exit: EXIT_NOTICE.exit },
      });
      const { controller, term } = await startController([], 0, {
        client,
        attachTo: TERMINAL_INFO.terminal_id,
      });
      historyPart(link.binary, 40, 0, 3);
      expect(controller.currentStatus.phase).toBe("opening");
      expect(term.options.disableStdin).toBe(true);
      expect(term.written).toEqual([]);
      link.drop();
      link.hello();
      await flush();
      expect(link.types()).toEqual(["terminal_attach", "terminal_attach"]);
      historyPart(link.binary, 40, 3, 7); // cannot finish the old transfer
      expect(term.written).toEqual([]);
      historyPart(link.binary, 40, 0, 3);
      historyPart(link.binary, 40, 3, 7);
      expect(term.written).toEqual(["history", expect.stringContaining("[process exited")]);
      expect(controller.currentStatus.phase).toBe("exited");
      expect(term.options.disableStdin).toBe(true);
      controller.dispose();
    });

    it("applies parts held before the reply and orders the final output before the exit notice", async () => {
      const { controller, term, link } = await startLinked([]);
      link.attach = () => multipart;
      link.ready();
      historyPart(link.binary, 40, 0, 3);
      historyPart(link.binary, 40, 3, 7);
      pushOutput(link.binary, 41, "last");
      link.exit();
      await flush();
      expect(term.written).toEqual(["history", "last", expect.stringContaining("[process exited")]);
      expect(controller.currentStatus.phase).toBe("exited");
      controller.dispose();
    });

    it("draws the new snapshot over the old screen and applies output after it", async () => {
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      link.attach = () => ({
        type: "terminal_attached",
        terminal: TERMINAL_INFO,
        snapshot: "SNAPSHOT",
        start_seq: 40,
      });
      link.drop();
      link.hello();
      await flush();
      expect(term.resets).toBe(1);
      expect(term.written.at(-1)).toBe("SNAPSHOT");
      // Output older than the snapshot is already on it; newer output is drawn.
      pushOutput(link.binary, 39, "old");
      pushOutput(link.binary, 41, "new");
      expect(term.written.at(-1)).toBe("new");
      expect(term.written).not.toContain("old");
      controller.dispose();
    });

    it("takes the stream id from the new attach", async () => {
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      link.attach = () => ({
        type: "terminal_attached",
        terminal: { ...TERMINAL_INFO, stream_id: 9 },
        snapshot: "",
        start_seq: 0,
      });
      link.drop();
      link.hello();
      await flush();
      term.input("a");
      expect(sent.map((frame) => frame.streamId)).toEqual([9]);
      controller.dispose();
    });

    it("keeps early output on the new stream and ignores the old stream", async () => {
      const { controller, term, link } = await startLinked([]);
      link.attach = () => ({
        terminal: { ...TERMINAL_INFO, stream_id: 9 },
        snapshot: "snapshot",
        start_seq: 1,
      });
      link.drop();
      link.hello();
      pushOutput(link.binary, 2, "stale");
      link.binary.handler?.(
        encodeBinaryFrame({
          kind: BinaryKind.PtyOutput,
          streamId: 9,
          seq: 2,
          payload: new TextEncoder().encode("fresh"),
        }).slice().buffer as ArrayBuffer,
      );
      await flush();
      expect(term.written.slice(-2)).toEqual(["snapshot", "fresh"]);
      expect(term.written).not.toContain("stale");
      controller.dispose();
    });

    it("comes back without attaching again when the same connection recovers", async () => {
      const { controller, link } = await startLinked([]);
      // A secure session that kept its daemon connection: degraded, then online.
      link.status("degraded");
      expect(controller.currentStatus.phase).toBe("reconnecting");
      link.status("online");
      await flush();
      expect(controller.currentStatus.phase).toBe("attached");
      expect(link.types()).toEqual(["terminal_open", "terminal_attach"]);
      controller.dispose();
    });

    it("shows a terminal that closed while away as closed and never opens a new shell", async () => {
      const { controller, term, link } = await startLinked([]);
      link.attach = () => {
        throw new ReinRequestError({
          code: "not_found",
          message: "terminal term_test does not exist on this daemon",
          hint: "List terminals and attach to one that is still open",
        } as never);
      };
      link.drop();
      link.hello();
      await flush();
      expect(controller.currentStatus.phase).toBe("closed");
      expect(link.types().filter((type) => type === "terminal_open")).toHaveLength(1);
      expect(term.options.disableStdin).toBe(true);
      controller.dispose();
    });

    it("attaches a terminal again", async () => {
      const { controller, link } = await startLinked([], { attachTo: TERMINAL_INFO.terminal_id });
      link.drop();
      link.hello();
      await flush();
      expect(link.types()).toEqual(["terminal_attach", "terminal_attach"]);
      expect(controller.currentStatus.phase).toBe("attached");
      controller.dispose();
    });

    it.each(["reconnecting", "closed"])("reports phone Paste as unsent while %s", async (phase) => {
      toasts.pushed.length = 0;
      const sent: BinaryFrame[] = [];
      const { controller, link } = await startLinked(sent);
      link.drop();
      if (phase === "closed") {
        link.attach = () => {
          throw new ReinRequestError({ code: "not_found", message: "gone", hint: null });
        };
        link.hello();
        await flush();
      }
      expect(controller.currentStatus.phase).toBe(phase);
      controller.paste("ls");
      expect(sent).toEqual([]);
      expect(toasts.pushed).toHaveLength(1);
      controller.dispose();
    });

    it("tells the person when input cannot be sent while reconnecting", async () => {
      toasts.pushed.length = 0;
      const sent: BinaryFrame[] = [];
      const { controller, link } = await startLinked(sent);
      link.drop();
      controller.send("ls\r");
      expect(sent).toEqual([]);
      expect(toasts.pushed).toHaveLength(1);
      controller.dispose();
    });
  });

  describe("resizing", () => {
    beforeEach(() => {
      vi.useFakeTimers();
      Object.defineProperty(globalThis, "ResizeObserver", {
        value: class {
          observe(): void {}
          disconnect(): void {}
        },
        configurable: true,
      });
    });
    afterEach(() => {
      vi.useRealTimers();
      Reflect.deleteProperty(globalThis, "ResizeObserver");
    });

    async function startSized(element = surface()) {
      const { client, link } = linkedClient([]);
      const controller = new TerminalController();
      await controller.start({
        client,
        threadId: null,
        host: "host_test",
        cwd: "/tmp",
        element,
      });
      const term = fakes.FakeTerminal.last;
      if (!term) throw new Error("xterm was not created");
      return { controller, term, link };
    }

    it.each(["pointerup", "pointercancel"])("fits and sends once on divider %s", async (end) => {
      let dragging = false;
      const element = Object.assign(surface(), {
        clientWidth: 800,
        clientHeight: 400,
        closest: (selector: string) => dragging && selector.includes("data-dragging"),
      });
      const { controller, term, link } = await startSized(element);
      Object.assign(window, {
        requestAnimationFrame: (frame: FrameRequestCallback) => setTimeout(() => frame(1), 16),
      });
      const release = () =>
        window.dispatchEvent(Object.assign(new Event(end), { isPrimary: true }));
      const resizes = () => link.requests.filter((request) => request.type === "terminal_resize");
      term.cols = 72;
      term.resizeHandler?.();
      release();
      await vi.advanceTimersByTimeAsync(20);
      expect(resizes()).toEqual([]);
      // The SDK's hit area extends beyond the divider. Neither pointer
      // event needs to target the handle itself.
      dragging = true;
      fit.mockImplementationOnce(() => {
        term.cols = 64;
        term.resizeHandler?.();
      });
      release();
      dragging = false;
      await vi.advanceTimersByTimeAsync(20);
      expect(resizes().map((request) => request.cols)).toEqual([64]);
      await vi.advanceTimersByTimeAsync(300);
      expect(resizes()).toHaveLength(1);
      controller.dispose();
    });

    it.each(["secure resume", "pending attach"])(
      "flushes the latest grid after a %s",
      async (mode) => {
        const { controller, term, link } = await startSized();
        let resume = () => link.status("online");
        if (mode === "pending attach") {
          link.attach = () =>
            new Promise((resolve) => {
              resume = () => resolve({ terminal: TERMINAL_INFO, snapshot: "", start_seq: 0 });
            });
          link.drop();
          link.hello();
        } else link.status("degraded");

        term.cols = 100;
        term.resizeHandler?.();
        term.cols = 124;
        term.rows = 42;
        term.resizeHandler?.();
        await vi.advanceTimersByTimeAsync(300);
        const resizes = () => link.requests.filter((request) => request.type === "terminal_resize");
        expect(resizes()).toEqual([]);
        resume();
        await vi.advanceTimersByTimeAsync(300);
        expect(resizes()).toEqual([
          { type: "terminal_resize", terminal_id: TERMINAL_INFO.terminal_id, cols: 124, rows: 42 },
        ]);
        controller.dispose();
      },
    );

    it("sends a failed resize once more with the current grid", async () => {
      const { controller, term, link } = await startSized();
      let failures = 0;
      link.resize = () => {
        failures += 1;
        if (failures === 1) {
          // The grid changed again while the failed request was in flight.
          term.cols = 120;
          throw new Error("the daemon was busy");
        }
        return { type: "ack" };
      };
      term.cols = 100;
      term.resizeHandler?.();
      await vi.advanceTimersByTimeAsync(200);
      const resizes = link.requests.filter((request) => request.type === "terminal_resize");
      expect(resizes.map((request) => request.cols)).toEqual([100, 120]);
      controller.dispose();
    });

    it("retries a failed resize only once", async () => {
      const { controller, term, link } = await startSized();
      link.resize = () => {
        throw new Error("the daemon was busy");
      };
      term.cols = 100;
      term.resizeHandler?.();
      await vi.advanceTimersByTimeAsync(1000);
      const resizes = link.requests.filter((request) => request.type === "terminal_resize");
      expect(resizes).toHaveLength(2);
      controller.dispose();
    });
  });

  describe("large input", () => {
    afterEach(() => {
      vi.useRealTimers();
    });

    const joined = (frames: BinaryFrame[]) => {
      const total = frames.reduce((sum, frame) => sum + frame.payload.length, 0);
      const bytes = new Uint8Array(total);
      let offset = 0;
      for (const frame of frames) {
        bytes.set(frame.payload, offset);
        offset += frame.payload.length;
      }
      return bytes;
    };

    it.each(["keyboard", "phone", "native", "empty", "denied", "stalled", "refused", "interrupt"])(
      "orders typing from the paste gesture through confirmation (%s)",
      async (outcome) => {
        vi.useFakeTimers();
        toasts.pushed.length = 0;
        const read = Promise.withResolvers<string>();
        vi.stubGlobal("navigator", {
          platform: "Win32",
          clipboard: { readText: () => read.promise },
        });
        try {
          const sent: BinaryFrame[] = [];
          const { client, link } = linkedClient(sent);
          client.terminalPasteAck = true;
          const input = surface();
          const { controller, term } = await startController(sent, 0, {
            client,
            view: { element: input },
          });
          if (outcome === "phone") controller.clipboard.start(input);
          else {
            Object.assign(term, { textarea: input });
            term.keyHandler?.({ type: "keydown", key: "v", ctrlKey: true } as KeyboardEvent);
          }
          term.input("a");
          await vi.advanceTimersByTimeAsync(151);
          term.input("\r");
          controller.send("reply", { position: 1, ordinal: 0 });
          expect(sent.map(payload)).toEqual(["reply"]);
          if (outcome === "native") {
            input.dispatchEvent(
              Object.assign(new Event("paste"), {
                clipboardData: { getData: () => "paste" },
              }),
            );
          }
          if (outcome === "stalled") await vi.advanceTimersByTimeAsync(11_000);
          if (outcome === "denied") read.reject(new Error("denied"));
          else read.resolve(outcome === "empty" ? "" : outcome === "native" ? "late" : "paste");
          // Where reading is refused it waits a moment longer, for the browser's own event.
          await vi.advanceTimersByTimeAsync(outcome === "denied" ? 1_600 : 0);
          if (outcome === "empty") expect(sent.map(payload)).toEqual(["reply", "a", "\r"]);
          else if (outcome === "denied" || outcome === "stalled") {
            expect(sent.map(payload)).toEqual(["reply"]);
            expect(toasts.pushed.at(-1)?.title).toBe("Paste cancelled");
          } else {
            expect(sent.map(payload)).toEqual(["reply", "paste"]);
            const seq = (sent[1] as BinaryFrame).seq;
            if (outcome === "interrupt") term.input("\x03");
            pushFrame(
              link.binary,
              BinaryKind.PtyPasteResult,
              seq,
              outcome === "refused" ? "\x00" : "\x01",
            );
            const keys =
              outcome === "refused" ? [] : outcome === "interrupt" ? ["\x03"] : ["a", "\r"];
            expect(sent.map(payload)).toEqual(["reply", "paste", ...keys]);
          }
          term.input("z");
          expect(sent.map(payload).at(-1)).toBe("z");
          controller.dispose();
        } finally {
          vi.unstubAllGlobals();
        }
      },
    );

    it.each(["accept", "refuse", "disconnect", "timeout", "single"])(
      "holds only this viewer's typing until paste confirmation (%s)",
      async (outcome) => {
        vi.useFakeTimers();
        toasts.pushed.length = 0;
        const sent: BinaryFrame[] = [];
        const { client, link } = linkedClient(sent);
        client.terminalPasteAck = true;
        const { controller, term } = await startController(sent, 0, { client });
        term.input("x");
        expect(sent.map(payload)).toEqual(["x"]);
        controller.paste(outcome === "single" ? "a" : "a".repeat(INPUT_CHUNK_BYTES + 1));
        const final = sent.at(-1) as BinaryFrame;
        expect(final.seq % 16).toBe(outcome === "single" ? 10 : 12);
        term.input("\r");
        controller.send("reply", { position: 1, ordinal: 0 });
        expect(payload(sent.at(-1) as BinaryFrame)).toBe("reply");
        const result = (seq: number, success: boolean) =>
          pushFrame(link.binary, BinaryKind.PtyPasteResult, seq, success ? "\x01" : "\x00");
        result(final.seq + 16, true);
        expect(sent.map(payload)).not.toContain("\r");
        const ok = outcome === "accept" || outcome === "single";
        if (outcome === "disconnect") {
          link.drop();
          link.hello();
          await flush();
        } else if (outcome === "timeout") await vi.advanceTimersByTimeAsync(21_000);
        else result(final.seq, ok);
        result(final.seq, true);
        term.input("z");
        expect(sent.map(payload).slice(-2)).toEqual([ok ? "\r" : "reply", "z"]);
        expect(toasts.pushed).toHaveLength(ok ? 0 : 1);
        controller.dispose();
      },
    );

    it.each([true, false])("marks one multi-frame paste only if announced (%s)", async (on) => {
      const sent: BinaryFrame[] = [];
      const { client } = linkedClient(sent);
      client.terminalPaste = on;
      const { controller, term } = await startController(sent, 0, { client });
      const paste = `\x1b[200~${"a".repeat(INPUT_CHUNK_BYTES * 2 - 10)}\x1b[201~`;
      term.input(paste);
      term.input("x");
      expect(sent.map(payload).join("")).toBe(`${paste}x`);
      expect(sent.map((frame) => frame.seq % 16)).toEqual(on ? [2, 4, 6, 0] : [0, 0]);
      expect(new Set(sent.slice(0, -1).map((frame) => Math.floor(frame.seq / 16))).size).toBe(1);
      controller.dispose();
    });

    it.each(["single", "first", "partial", "still busy", "older"])(
      "interrupts a blocked paste without sending Enter or waiting for an ack (%s)",
      async (stage) => {
        vi.useFakeTimers();
        const sent: BinaryFrame[] = [];
        const { client, link } = linkedClient(sent);
        client.terminalPaste = stage !== "older";
        client.terminalPasteAck = stage !== "older";
        const { controller, term } = await startController(sent, 0, { client });
        const partial = stage === "partial" || stage === "still busy";
        link.refuse = () => (partial && !sent.length ? null : new Error("window is full"));
        controller.paste(stage === "single" ? "cmd" : "x".repeat(INPUT_CHUNK_BYTES + 1));
        term.input("\r");
        if (stage !== "still busy") link.refuse = null;
        term.input("\x03");
        if (stage === "still busy") {
          expect(sent).toHaveLength(1);
          link.refuse = null;
          await vi.advanceTimersByTimeAsync(50);
        }
        expect(sent.map((frame) => frame.seq % 16)).toEqual(partial ? [2, 8, 0] : [0]);
        if (partial) expect(sent[1]?.seq).toBe((sent[0] as BinaryFrame).seq + 6);
        expect(sent.map(payload).slice(Number(partial))).toEqual(partial ? ["", "\x03"] : ["\x03"]);
        await vi.advanceTimersByTimeAsync(21_000);
        term.input("z");
        expect(sent.map(payload).slice(Number(partial))).toEqual(
          partial ? ["", "\x03", "z"] : ["\x03", "z"],
        );
        controller.dispose();
      },
    );

    it("aborts a negotiated paste without sending a second plain end marker", async () => {
      vi.useFakeTimers();
      const sent: BinaryFrame[] = [];
      const { client, link } = linkedClient(sent);
      client.terminalPaste = true;
      const { controller, term } = await startController(sent, 0, { client });
      link.refuse = () => (sent.length ? new Error("window is full") : null);
      term.input(`\x1b[200~${"a".repeat(INPUT_CHUNK_BYTES)}\x1b[201~`);
      term.input("\r");
      await vi.advanceTimersByTimeAsync(11_000);
      link.refuse = null;
      term.input("x");
      expect(sent.map((frame) => frame.seq % 16)).toEqual([2, 8, 0]);
      expect(sent.slice(1).map(payload)).toEqual(["", "x"]);
      controller.dispose();
    });

    it.each([true, false])("refuses oversized pastes before sending (%s)", async (on) => {
      toasts.pushed.length = 0;
      const sent: BinaryFrame[] = [];
      const { client } = linkedClient(sent);
      client.terminalPaste = on;
      const { controller } = await startController(sent, 0, { client });
      controller.paste("x".repeat(on ? 1024 * 1024 + 1 : 512 * 1024));
      expect(sent).toEqual([]);
      expect(toasts.pushed.at(-1)?.title).toBe(i18n.t("thread:terminal.pasteTooLarge"));
      controller.dispose();
    });

    it("splits an accepted paste into ordered frames that each fit", async () => {
      const sent: BinaryFrame[] = [];
      const { controller, term } = await startController(sent);
      const paste = `\x1b[200~${"echo hello world; ".repeat(40_000)}\x1b[201~`;
      term.input(paste);
      expect(sent.length).toBeGreaterThanOrEqual(4);
      for (const frame of sent) {
        expect(frame.payload.length).toBeLessThanOrEqual(INPUT_CHUNK_BYTES);
        expect(frame.payload.length).toBeLessThanOrEqual(512 * 1024);
      }
      expect(new TextDecoder().decode(joined(sent))).toBe(paste);
      controller.dispose();
    });

    it("never splits a character across frames", async () => {
      const sent: BinaryFrame[] = [];
      const { controller, term } = await startController(sent);
      // Four-byte characters (a surrogate pair each) and three-byte ones, so
      // a byte cut at 32 KiB lands inside a character.
      const paste = "a😀é€".repeat(20_000);
      term.input(paste);
      expect(sent.length).toBeGreaterThan(1);
      const strict = new TextDecoder("utf-8", { fatal: true });
      const pieces = sent.map((frame) => strict.decode(frame.payload));
      expect(pieces.join("")).toBe(paste);
      controller.dispose();
    });

    it("waits out a busy transport and keeps keystrokes behind the paste", async () => {
      vi.useFakeTimers();
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      let refusals = 0;
      link.refuse = () => {
        // The third chunk finds the send window full twice.
        if (sent.length === 2 && refusals < 2) {
          refusals += 1;
          return new Error("retransmit window is full");
        }
        return null;
      };
      const paste = "x".repeat(INPUT_CHUNK_BYTES * 3);
      term.input(paste);
      term.input("TYPED");
      // The paste is still going out: the keystroke waits behind it.
      expect(sent).toHaveLength(2);
      expect(sent.map(payload)).not.toContain("TYPED");
      await vi.advanceTimersByTimeAsync(1000);
      expect(sent.map(payload).join("")).toBe(`${paste}TYPED`);
      expect(payload(sent.at(-1) as BinaryFrame)).toBe("TYPED");
      controller.dispose();
    });

    async function startBlockedPaste() {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      link.refuse = () => (sent.length ? new Error("window is full") : null);
      const prefix = "\x1b[200~".padEnd(INPUT_CHUNK_BYTES, "x");
      term.input(`${prefix}tail\x1b[201~`);
      term.input("\r");
      expect(sent).toHaveLength(1);
      return { controller, term, link, sent };
    }

    it("never sends the tail, a marker or Enter on a new session", async () => {
      const { controller, link, sent } = await startBlockedPaste();
      link.drop();
      link.refuse = null;
      link.hello();
      await flush();
      expect(sent.slice(1)).toEqual([]);
      expect(toasts.pushed.map((toast) => toast.title)).toEqual([
        i18n.t("thread:terminal.inputNotSent"),
      ]);
      controller.dispose();
    });

    it("drops a paste no frame of which went out, with what was typed after it", async () => {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      link.refuse = () => new Error("window is full");
      term.input("k");
      term.input(`${"\x1b[200~".padEnd(INPUT_CHUNK_BYTES, "x")}tail\x1b[201~`);
      term.input("\r");
      expect(sent).toEqual([]);
      link.drop();
      link.refuse = null;
      link.hello();
      await flush();
      await vi.advanceTimersByTimeAsync(1_000);
      // The key from before the paste is the person's, wherever it lands.
      expect(sent.map(payload)).toEqual(["k"]);
      expect(toasts.pushed.map((toast) => toast.title)).toEqual([
        i18n.t("thread:terminal.inputNotSent"),
      ]);
      controller.dispose();
    });

    it.each(["confirmed", "older daemon"])(
      "never sends the Enter behind a paste that may not have been written (%s)",
      async (kind) => {
        vi.useFakeTimers();
        toasts.pushed.length = 0;
        const sent: BinaryFrame[] = [];
        const { client, link } = linkedClient(sent);
        client.terminalPaste = kind === "confirmed";
        client.terminalPasteAck = kind === "confirmed";
        const { controller, term } = await startController(sent, 0, { client });
        controller.paste("rm -r build");
        if (kind === "confirmed") {
          pushFrame(link.binary, BinaryKind.PtyPasteResult, (sent[0] as BinaryFrame).seq, "\x01");
        }
        link.refuse = () => new Error("window is full");
        term.input("\r");
        link.drop();
        link.refuse = null;
        link.hello();
        await flush();
        await vi.advanceTimersByTimeAsync(1_000);
        expect(sent.map(payload)).toEqual(["rm -r build"]);
        expect(toasts.pushed.map((toast) => toast.title)).toEqual([
          i18n.t("thread:terminal.inputNotSent"),
        ]);
        // The new viewer starts afresh: a key that waits there is only a key.
        link.refuse = () => new Error("window is full");
        term.input("k");
        link.drop();
        link.refuse = null;
        link.hello();
        await flush();
        await vi.advanceTimersByTimeAsync(1_000);
        expect(sent.map(payload)).toEqual(["rm -r build", "k"]);
        controller.dispose();
      },
    );

    it.each([true, false])(
      "holds an old paste for written only once typing got out behind it (%s)",
      async (isTypedBehind) => {
        vi.useFakeTimers();
        toasts.pushed.length = 0;
        const sent: BinaryFrame[] = [];
        const { client, link } = linkedClient(sent);
        client.terminalPaste = false;
        client.terminalPasteAck = false;
        const { controller, term } = await startController(sent, 0, { client });
        controller.paste("echo done");
        await vi.advanceTimersByTimeAsync(31_000);
        const before = isTypedBehind ? ["echo done", "j"] : ["echo done"];
        if (isTypedBehind) term.input("j");
        // What xterm answers or reports by itself says nothing about the paste.
        controller.send("reply", { position: 1, ordinal: 0 });
        const reports = ["\x1b[O", "\x1b[<0;1;1M", "\x1b[M !!"];
        term.input(reports[0] as string);
        term.input(reports[1] as string);
        term.binaryInput(reports[2] as string);
        link.refuse = () => new Error("window is full");
        term.input("\r");
        link.drop();
        link.refuse = null;
        link.hello();
        await flush();
        await vi.advanceTimersByTimeAsync(1_000);
        const after = isTypedBehind ? ["\r"] : [];
        expect(sent.map(payload)).toEqual([...before, "reply", ...reports, ...after]);
        expect(toasts.pushed.map((toast) => toast.title)).toEqual(
          isTypedBehind ? [] : [i18n.t("thread:terminal.inputNotSent")],
        );
        controller.dispose();
      },
    );

    it("drops the tail and Enter when a fresh attach replaces the viewer in place", async () => {
      const { controller, term, link, sent } = await startBlockedPaste();
      link.refuse = null;
      link.ready();
      await flush();
      term.input("x");
      expect(sent.slice(1).map(payload)).toEqual(["x"]);
      expect(toasts.pushed.map((toast) => toast.title)).toEqual([
        i18n.t("thread:terminal.inputNotSent"),
      ]);
      controller.dispose();
    });

    it("continues a partial paste before Enter when the secure session resumes in place", async () => {
      const { controller, link, sent } = await startBlockedPaste();
      link.status("degraded");
      link.refuse = null;
      link.status("online");
      expect(sent.slice(1).map(payload)).toEqual(["tail\x1b[201~", "\r"]);
      expect(toasts.pushed).toEqual([]);
      controller.dispose();
    });

    it("aborts an expired paste on resume without sending the tail or Enter", async () => {
      const { controller, link, sent } = await startBlockedPaste();
      link.status("degraded");
      await vi.advanceTimersByTimeAsync(11_000);
      link.status("online");
      // Give the scheduled abort a clear send window.
      link.refuse = null;
      await vi.advanceTimersByTimeAsync(300);
      expect(sent.slice(1).map((frame) => frame.seq % 16)).toEqual([8]);
      expect(sent.slice(1).map(payload)).toEqual([""]);
      expect(toasts.pushed).toHaveLength(1);
      controller.dispose();
    });

    it("does not renew a paste deadline after the second part", async () => {
      vi.useFakeTimers();
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      const start = Date.now();
      link.refuse = () => {
        if (Date.now() - start < sent.length * 6000) return new Error("window is full");
        return null;
      };
      term.input("a".repeat(3 * INPUT_CHUNK_BYTES));
      term.input("\r");
      await vi.advanceTimersByTimeAsync(12_500);
      expect(sent.map((frame) => frame.seq % 16)).toEqual([2, 4, 8]);
      expect(payload(sent.at(-1) as BinaryFrame)).toBe("");
      controller.dispose();
    });

    it("clears blocked input and its retry on live exit and rejects the phone key row", async () => {
      const { controller, term, link, sent } = await startBlockedPaste();
      expect(vi.getTimerCount()).toBe(1);
      link.exit();
      expect(controller.currentStatus.phase).toBe("exited");
      expect(vi.getTimerCount()).toBe(0);
      expect(term.options.disableStdin).toBe(true);
      controller.send("\r");
      expect(controller).toHaveProperty("input.length", 0);
      expect(sent).toHaveLength(1);
      controller.dispose();
    });

    it("disables stdin and rejects direct input when attaching to an exited process", async () => {
      const sent: BinaryFrame[] = [];
      const { client, link } = linkedClient(sent);
      link.attach = () => ({
        terminal: { ...TERMINAL_INFO, alive: false, exit: EXIT_NOTICE.exit },
        snapshot: "finished",
        start_seq: 0,
      });
      const { controller, term } = await startController(sent, 0, {
        client,
        attachTo: TERMINAL_INFO.terminal_id,
      });
      expect(controller.currentStatus.phase).toBe("exited");
      expect(term.options.disableStdin).toBe(true);
      controller.send("\r");
      expect(controller).toHaveProperty("input.length", 0);
      expect(sent).toEqual([]);
      controller.dispose();
    });

    it("retries only the abort when the window drains without another key", async () => {
      vi.useFakeTimers();
      toasts.pushed.length = 0;
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      link.refuse = () => (sent.length ? new Error("window is full") : null);
      term.input(`\x1b[200~${"y".repeat(INPUT_CHUNK_BYTES * 3)}\x1b[201~`);
      await vi.advanceTimersByTimeAsync(21_000);
      expect(sent).toHaveLength(1);
      expect(toasts.pushed).toHaveLength(1);
      link.refuse = null;
      await vi.advanceTimersByTimeAsync(1000);
      expect(sent.slice(1).map(payload)).toEqual([""]);
      expect(sent.slice(1).map((frame) => frame.seq % 16)).toEqual([8]);
      expect(toasts.pushed).toHaveLength(1);
      controller.dispose();
    });

    it("aborts a paste that was cut short and says so", async () => {
      toasts.pushed.length = 0;
      const sent: BinaryFrame[] = [];
      const { controller, term, link } = await startLinked(sent);
      // The connection goes after the first chunk.
      link.refuse = () => (sent.length >= 1 ? new Error("the socket is closed") : null);
      term.input(`\x1b[200~${"y".repeat(INPUT_CHUNK_BYTES * 3)}\x1b[201~`);
      expect(sent).toHaveLength(1);
      expect(toasts.pushed).toHaveLength(1);
      // Back: discard the reservation before sending another key.
      link.refuse = null;
      term.input("z");
      expect(sent.slice(1).map(payload)).toEqual(["", "z"]);
      expect(sent.slice(1).map((frame) => frame.seq % 16)).toEqual([8, 0]);
      controller.dispose();
    });
  });

  it("sends legacy mouse reports byte for byte", async () => {
    const sent: BinaryFrame[] = [];
    const { controller, term } = await startController(sent);
    // X10 encoding: button and coordinates are bytes past 0x7f, not UTF-8.
    term.binaryInput("\x1b[M \x80\x83");
    expect(sent).toHaveLength(1);
    expect(Array.from(sent[0]?.payload ?? [])).toEqual([0x1b, 0x5b, 0x4d, 0x20, 0x80, 0x83]);
    expect(sent[0]?.seq).toBe(0);
    controller.dispose();
  });
});
