import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TerminalExit } from "@/gen";
import {
  type BinaryFrame,
  BinaryKind,
  decodeBinaryFrame,
  encodeBinaryFrame,
  ptyInputReplySeq,
} from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import type { TerminalShellChoice } from "./terminal-controller";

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
    options: Record<string, unknown> = {};

    constructor() {
      FakeTerminal.last = this;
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
    onResize() {
      return { dispose: () => undefined };
    }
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
    hasSelection(): boolean {
      return false;
    }
    private writeCallbacks: Array<(() => void) | undefined> = [];
    write(_data: string | Uint8Array, callback?: () => void): void {
      // xterm's WriteBuffer keeps writes queued and parses them later, in the
      // order they were handed in. A write without a callback gives the test
      // nothing to observe, so only the callbacks are queued.
      if (callback) this.writeCallbacks.push(callback);
    }
    focus(): void {}
    reset(): void {}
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
  }

  return { FakeTerminal };
});

vi.mock("@xterm/xterm", () => ({ Terminal: fakes.FakeTerminal }));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class {} }));
vi.mock("@xterm/addon-search", () => ({ SearchAddon: class {} }));
vi.mock("@xterm/addon-web-links", () => ({ WebLinksAddon: class {} }));
vi.mock("@xterm/addon-webgl", () => ({ WebglAddon: class {} }));

const { PENDING_FRAMES_MAX, TerminalController } = await import("./terminal-controller");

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

type BinarySink = { handler: ((data: ArrayBuffer) => void) | null };

function fakeClient(
  sent: BinaryFrame[],
  binary: BinarySink,
  startSeq = 0,
  requests: Array<Record<string, unknown>> = [],
  exit: TerminalExit | null = null,
) {
  return {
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
          snapshot: "",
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
    sendBinary: (bytes: Uint8Array) => {
      const frame = decodeBinaryFrame(bytes);
      if (frame) sent.push(frame);
    },
  } as unknown as ReinClient;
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
  } = {},
) {
  const controller = new TerminalController();
  const binary: BinarySink = { handler: null };
  await controller.start({
    client: extra.client ?? fakeClient(sent, binary, startSeq, extra.requests, extra.exit ?? null),
    threadId: null,
    host: "host_test",
    cwd: "/tmp",
    element: { clientWidth: 0, clientHeight: 0 } as HTMLElement,
    shell: extra.shell ?? null,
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
      value: {
        matchMedia: () => ({
          matches: false,
          addEventListener: () => undefined,
          removeEventListener: () => undefined,
        }),
      },
      configurable: true,
    });
    const classList = { contains: () => false };
    Object.defineProperty(globalThis, "document", {
      value: {
        documentElement: {
          getAttribute: () => null,
          classList,
        },
      },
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
    const data = new TextEncoder().encode("history");
    const part = (seq: number, start: number, end: number) => {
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
    };
    part(4, 0, 3);
    part(4, 3, data.length);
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

  it("stops viewing a borrowed terminal when its view goes, and can view it again", async () => {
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

  it("keeps viewing a borrowed terminal while another view on the connection shows it", async () => {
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

  it("closes a terminal it opened itself when the view goes", async () => {
    const requests: Array<Record<string, unknown>> = [];
    const { controller } = await startController([], 0, { requests });
    controller.dispose();
    await Promise.resolve();
    expect(requests.map((request) => request.type)).toContain("terminal_close");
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
        element: { clientWidth: 0, clientHeight: 0 } as HTMLElement,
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

    it("closes the daemon's terminal when the view goes away before the open answers", async () => {
      const requests: Array<Record<string, unknown>> = [];
      const binary: BinarySink = { handler: null };
      const { client, answer } = slowOpenClient(requests, binary);
      const { controller, started } = begin(client);
      await Promise.resolve();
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
});
