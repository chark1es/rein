import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal } from "@xterm/xterm";

import type { TerminalExit } from "@/gen";
import {
  AckTracker,
  type BinaryFrame,
  BinaryKind,
  decodeBinaryFrame,
  encodeBinaryFrame,
  PTY_INPUT_REPLY,
  ptyInputReplySeq,
  SnapshotAssembler,
} from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";
import { leavesTerminal } from "./focus-controls";
import type { TerminalQueryReply } from "./terminal-reply";
import { registerTerminalQueryHooks, TerminalQueryTracker } from "./terminal-reply";
import { currentTerminalTheme } from "./theme";

/**
 * `reconnecting`: the connection dropped after the terminal attached; xterm
 * keeps its screen and the terminal attaches again when the daemon is back.
 * `closed`: the terminal ended while this view was away, so there is nothing
 * to attach to; a new shell is never opened in its place.
 */
export type TerminalPhase =
  | "opening"
  | "attached"
  | "reconnecting"
  | "closed"
  | "exited"
  | "error"
  | "offline";

export type TerminalStatus = {
  phase: TerminalPhase;
  message?: string;
  hint?: string;
  exit?: TerminalExit;
};

/** The executable and arguments a terminal opens with; `null` is the host default. */
export type TerminalShellChoice = { path: string; args: string[] };

export type TerminalControllerOptions = {
  client: ReinClient;
  threadId: string | null;
  host: string;
  cwd: string;
  element: HTMLElement;
  /** Shell to spawn; omitted or `null` opens the host default. */
  shell?: TerminalShellChoice | null;
  /**
   * A terminal the daemon already opened (a project action's, ADR-147): the
   * view attaches to it instead of opening a shell, and leaves it running
   * when the view goes away; closing its tab closes it.
   */
  attachTo?: string | null;
  /** Id of the element that describes xterm's input (the way out of it). */
  inputDescribedBy?: string;
  reducedMotion?: boolean;
  onStatus?: (status: TerminalStatus) => void;
  /** The executable the daemon actually spawned, once the terminal opens. */
  onShell?: (shell: string) => void;
  /** A title the program set with an OSC sequence. */
  onTitle?: (title: string) => void;
  onDimensions?: (dimensions: { cols: number; rows: number }) => void;
};

const RESIZE_DEBOUNCE_MS = 120;

/**
 * Largest PTY input frame. A bigger paste goes out as several frames in
 * order: the paired transport refuses a frame over 512 KiB, and smaller
 * frames let the send window drain between them.
 */
export const INPUT_CHUNK_BYTES = 32 * 1024;

/** How long input waits for a full send window before it is given up. */
const INPUT_BUSY_LIMIT_MS = 10_000;
const INPUT_RETRY_MS = 50;
const PASTE_END_RETRY_MS = 250;

const PASTE_START = "\u001b[200~";
const PASTE_END = "\u001b[201~";
const PASTE_END_BYTES = new TextEncoder().encode(PASTE_END);

/**
 * Splits UTF-8 bytes into pieces of at most `max` bytes, never inside a
 * character, so a surrogate pair (one four-byte character) is never cut.
 */
export function splitUtf8(bytes: Uint8Array, max: number): Uint8Array[] {
  if (bytes.length <= max) return [bytes];
  const pieces: Uint8Array[] = [];
  let start = 0;
  while (start < bytes.length) {
    let end = Math.min(start + max, bytes.length);
    if (end < bytes.length) {
      // Back up over continuation bytes (10xxxxxx) to the character's start.
      let cut = end;
      while (cut > start && ((bytes[cut] ?? 0) & 0xc0) === 0x80) cut -= 1;
      if (cut > start) end = cut;
    }
    pieces.push(bytes.subarray(start, end));
    start = end;
  }
  return pieces;
}

/** Input waiting to be sent, in the order it was typed or pasted. */
type InputItem = {
  chunks: Uint8Array[];
  /** The flag word for the frame (a marked query answer, or 0). */
  seq: number;
  /** A bracketed paste: cut short, the program must be told it ended. */
  bracketed: boolean;
  /** Chunks already sent. */
  sent: number;
};

/** The send window is full for now; the same frame can go a moment later. */
function sendWindowFull(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error);
  return /window is full|backpressure/i.test(message);
}

function isNotFound(error: unknown): boolean {
  return error instanceof ReinRequestError && error.proto.code === "not_found";
}

/**
 * Output frames held while the terminal opens, before the attach says where
 * the stream starts. The attach snapshot carries the screen, so frames past
 * this are dropped and a resync snapshot draws it whole again.
 */
export const PENDING_FRAMES_MAX = 512;

/**
 * Owns one xterm instance and its daemon session (ADR-007).
 *
 * Input and output use binary frames; resize is a JSON request so the daemon
 * can apply the smallest attached viewport. Acks are sent after xterm's write
 * callback fires, which is the only point at which the bytes are really on
 * screen and the daemon may release more credit.
 */
/**
 * Live views of borrowed terminals, per client. A connection is one viewer
 * of a terminal however many views show it, so it detaches only when the
 * last one goes.
 */
const borrowedViews = new WeakMap<object, Map<string, number>>();

function borrowedViewCount(client: object, terminalId: string): number {
  return borrowedViews.get(client)?.get(terminalId) ?? 0;
}

function borrowView(client: object, terminalId: string): void {
  let views = borrowedViews.get(client);
  if (!views) {
    views = new Map();
    borrowedViews.set(client, views);
  }
  views.set(terminalId, (views.get(terminalId) ?? 0) + 1);
}

function releaseView(client: object, terminalId: string): number {
  const views = borrowedViews.get(client);
  const left = Math.max((views?.get(terminalId) ?? 0) - 1, 0);
  if (left === 0) views?.delete(terminalId);
  else views?.set(terminalId, left);
  return left;
}

function detach(client: TerminalControllerOptions["client"], terminalId: string): void {
  // An older daemon has no detach; its viewer goes when the socket closes.
  void client.request({ type: "terminal_detach", terminal_id: terminalId }).catch(() => undefined);
}

export class TerminalController {
  private client: ReinClient | null = null;
  private term: Terminal | null = null;
  private fitAddon: FitAddon | null = null;
  private searchAddon: SearchAddon | null = null;
  private element: HTMLElement | null = null;
  private terminalId = "";
  private streamId = 0;
  private tracker: AckTracker | null = null;
  private readonly snapshotParts = new SnapshotAssembler();
  /** The reply is in, but the screen and any queued frames must be drawn first. */
  private pendingAttach: { initial: boolean; shell: string; snapshotSeq: number | null } | null =
    null;
  /** How the process ended, kept so a later snapshot can show it again. */
  private exit: TerminalExit | null = null;
  private pending: BinaryFrame[] = [];
  private disposers: Array<() => void> = [];
  private resizeObserver: ResizeObserver | null = null;
  private themeObserver: MutationObserver | null = null;
  private mediaQuery: MediaQueryList | null = null;
  private mediaListener: (() => void) | null = null;
  private resizeTimer: ReturnType<typeof setTimeout> | null = null;
  private ackTimer: ReturnType<typeof setTimeout> | null = null;
  private disposed = false;
  /** Opening failed: nothing will apply held frames, so none are held. */
  private failed = false;
  /** The terminal was opened by someone else; dispose leaves it running. */
  private borrowed = false;
  private onStatus: ((status: TerminalStatus) => void) | undefined;
  private onShell: ((shell: string) => void) | undefined;
  private onTitle: ((title: string) => void) | undefined;
  private onDimensions: ((dimensions: { cols: number; rows: number }) => void) | undefined;
  private status: TerminalStatus = { phase: "opening" };
  /** Answers xterm owes the program since the last data chunk. */
  private readonly queryTracker = new TerminalQueryTracker();
  /** Input not yet sent, oldest first; keystrokes wait behind a paste. */
  private input: InputItem[] = [];
  private inputTimer: ReturnType<typeof setTimeout> | null = null;
  private inputBusySince: number | null = null;
  /** A bracketed paste was cut short: its end marker goes before any input. */
  private pasteEndOwed = false;
  /** Tells a stale re-attach answer from the current one. */
  private attachGeneration = 0;
  /** The attached status to return to when the same connection recovers. */
  private liveStatus: TerminalStatus | null = null;
  /** Tells a stale resize answer from the latest one. */
  private resizeGeneration = 0;
  private resizePending = false;

  async start(options: TerminalControllerOptions): Promise<void> {
    this.client = options.client;
    this.element = options.element;
    this.onStatus = options.onStatus;
    this.onShell = options.onShell;
    this.onTitle = options.onTitle;
    this.onDimensions = options.onDimensions;

    if (options.client.getSnapshot().status !== "online") {
      this.emit({
        phase: "offline",
        message: i18n.t("thread:terminal.daemonOffline"),
        hint: i18n.t("thread:terminal.offlineHint"),
      });
      return;
    }

    // Phones get a slightly larger grid: the prototype's 46-column phone
    // terminal is the smallest view any desktop viewer can be squeezed to.
    const compact = window.matchMedia?.("(max-width: 639px)").matches ?? false;
    const term = new Terminal({
      fontFamily:
        '"Geist Mono Variable", "DejaVu Sans Mono", ui-monospace, SFMono-Regular, monospace',
      fontSize: compact ? 12 : 12.5,
      // xterm multiplies the measured cell height by this. 1.18 lands on the
      // prototype's 18 px row pitch at 12 px on phones; 1.12 keeps desktops at
      // 19 px at 12.5 px.
      lineHeight: compact ? 1.18 : 1.12,
      letterSpacing: 0,
      cursorBlink: !options.reducedMotion,
      cursorStyle: "bar",
      scrollback: 5000,
      scrollOnUserInput: true,
      rightClickSelectsWord: true,
      theme: currentTerminalTheme(),
      allowTransparency: true,
    });
    this.term = term;
    term.open(options.element);
    // xterm's input announces how to leave it (ADR-063).
    if (options.inputDescribedBy) {
      term.textarea?.setAttribute("aria-describedby", options.inputDescribedBy);
    }

    const fit = new FitAddon();
    term.loadAddon(fit);
    this.fitAddon = fit;
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      term.loadAddon(webgl);
    } catch {
      // Canvas renderer is the intentional fallback on GPUs and drivers that
      // refuse a WebGL context; nothing else changes.
    }
    term.loadAddon(
      new WebLinksAddon((_event, uri) => {
        window.open(uri, "_blank", "noopener,noreferrer");
      }),
    );
    const search = new SearchAddon();
    term.loadAddon(search);
    this.searchAddon = search;

    this.bindInput(term);
    this.bindBinary();
    this.bindTerminalEvents();
    this.bindTheme();
    this.observeSize();
    this.fitNow();

    try {
      const cols = Math.max(term.cols, 2);
      const rows = Math.max(term.rows, 1);
      if (options.attachTo) {
        // Someone else opened it (a project action): attach only.
        this.borrowed = true;
        this.terminalId = options.attachTo;
        borrowView(options.client, options.attachTo);
      } else {
        const opened = await options.client.request({
          type: "terminal_open",
          thread_id: options.threadId,
          host: options.host,
          cwd: options.cwd,
          shell: options.shell?.path ?? null,
          args: options.shell?.args ?? [],
          cols,
          rows,
        });
        if (this.disposed) {
          // The view went away while the terminal was being opened: the
          // daemon's terminal has no viewer to close it later, so close it now.
          void options.client
            .request({ type: "terminal_close", terminal_id: opened.terminal.terminal_id })
            .catch(() => undefined);
          return;
        }
        this.terminalId = opened.terminal.terminal_id;
        this.streamId = opened.terminal.stream_id;
        // Frames of another stream were held before this one was known.
        this.pending = this.pending.filter((frame) => frame.streamId === this.streamId);
        this.onShell?.(opened.terminal.shell);
      }

      // From here on even the first attach can recover without replacing the shell.
      this.bindConnection(options.client);
      await this.attach(true);
    } catch (error) {
      this.pending = [];
      if (this.disposed) return;
      this.failed = true;
      this.fail(error);
    }
  }

  /** Frames held for the attach; for tests. */
  pendingFrameCount(): number {
    return this.pending.length;
  }

  /**
   * Sends raw text as PTY input (used by the phone key row and tests).
   *
   * `reply` names the output chunk that carried the query's first byte and
   * the query's index among the queries that start there, or null for typed
   * input. The daemon writes one answer per `(position, ordinal)` and decides
   * whether this viewer may answer it: a reply is never dropped here, because
   * the identity is the same for every viewer that parsed the starting chunk.
   */
  send(data: string, reply: TerminalQueryReply | null = null): void {
    if (!this.client || this.streamId === 0) return;
    const seq =
      reply === null
        ? 0
        : reply.position > 0
          ? ptyInputReplySeq(reply.position, reply.ordinal)
          : PTY_INPUT_REPLY;
    const bracketed = data.startsWith(PASTE_START) && data.endsWith(PASTE_END);
    this.enqueueInput(new TextEncoder().encode(data), seq, bracketed);
  }

  /**
   * Pastes text the way xterm does: wrapped in bracketed-paste markers when
   * the program asked for them, with line endings the program expects.
   */
  paste(text: string): void {
    // xterm silently ignores paste when stdin is disabled.
    if (this.term?.options.disableStdin) this.notSent(false);
    else if (this.term) this.term.paste(text);
    else this.send(text);
  }

  /** Sends raw bytes, such as a legacy mouse report, exactly as given. */
  private sendBytes(bytes: Uint8Array): void {
    if (!this.client || this.streamId === 0) return;
    this.enqueueInput(bytes, 0, false);
  }

  /** Queues input behind anything still going out, and sends what it can. */
  private enqueueInput(bytes: Uint8Array, seq: number, bracketed: boolean): void {
    if (bytes.length === 0) return;
    if (
      this.status.phase === "reconnecting" ||
      this.status.phase === "closed" ||
      this.status.phase === "exited" ||
      this.status.phase === "error"
    ) {
      // Nobody is attached to write it: say so rather than lose it quietly.
      this.notSent(false);
      return;
    }
    // A new key can wake a waiting end marker immediately.
    if (this.pasteEndOwed && !this.input.length && this.inputTimer) {
      clearTimeout(this.inputTimer);
      this.inputTimer = null;
    }
    const chunks = splitUtf8(bytes, INPUT_CHUNK_BYTES);
    this.input.push({ chunks, seq, bracketed: bracketed && chunks.length > 1, sent: 0 });
    this.pumpInput();
  }

  /** Sends queued input in order until it is all out or the window is full. */
  private pumpInput(): void {
    if (this.inputTimer || this.disposed || this.status.phase !== "attached") return;
    const stuck = this.sendQueued();
    if (stuck && this.pasteEndOwed && !this.input.length) {
      this.retryInputAfter(PASTE_END_RETRY_MS);
    } else if (stuck === "busy") this.waitForWindow();
    else if (stuck === "failed") this.dropInput();
  }

  /** Sends what it can; says why it stopped short, or null when all is out. */
  private sendQueued(): "busy" | "failed" | null {
    if (this.pasteEndOwed) {
      const result = this.sendFrame(PASTE_END_BYTES, 0);
      if (result !== "sent") return result;
      this.pasteEndOwed = false;
      this.inputBusySince = null;
    }
    for (let item = this.input[0]; item; item = this.input[0]) {
      const chunk = item.chunks[item.sent];
      if (chunk) {
        const result = this.sendFrame(chunk, item.seq);
        if (result !== "sent") return result;
        this.inputBusySince = null;
        item.sent += 1;
      }
      if (item.sent >= item.chunks.length) this.input.shift();
    }
    return null;
  }

  private sendFrame(payload: Uint8Array, seq: number): "sent" | "busy" | "failed" {
    if (!this.client || this.streamId === 0) return "failed";
    try {
      this.client.sendBinary(
        encodeBinaryFrame({ kind: BinaryKind.PtyInput, streamId: this.streamId, seq, payload }),
      );
      return "sent";
    } catch (error) {
      return sendWindowFull(error) ? "busy" : "failed";
    }
  }

  /** The send window is full: try the same frame again shortly. */
  private waitForWindow(): void {
    const now = Date.now();
    this.inputBusySince ??= now;
    if (now - this.inputBusySince >= INPUT_BUSY_LIMIT_MS) {
      this.dropInput();
      return;
    }
    this.retryInputAfter(INPUT_RETRY_MS);
  }

  private retryInputAfter(delay: number): void {
    this.inputTimer = setTimeout(() => {
      this.inputTimer = null;
      this.pumpInput();
    }, delay);
  }

  private cancelInputRetry(): void {
    if (this.inputTimer) clearTimeout(this.inputTimer);
    this.inputTimer = null;
    this.inputBusySince = null;
  }

  /**
   * Gives up on queued input after the connection refused it. A bracketed
   * paste that was cut short owes the program its end marker, or the
   * program stays in paste mode and takes everything after as pasted text;
   * the marker goes first once input can be sent again.
   */
  private dropInput(): void {
    this.cancelInputRetry();
    const dropped = this.input.splice(0);
    if (dropped.some((item) => item.bracketed && item.sent > 0)) this.pasteEndOwed = true;
    this.notSent(dropped.some((item) => item.sent > 0));
    // Give up on the payload, never on closing paste mode. A paused viewer
    // restarts its pump on recovery, even if no other key is pressed.
    if (this.pasteEndOwed && this.status.phase === "attached") {
      this.retryInputAfter(PASTE_END_RETRY_MS);
    }
  }

  private notSent(partly: boolean): void {
    pushToast({
      title: partly
        ? i18n.t("thread:terminal.inputPartlySent")
        : i18n.t("thread:terminal.inputNotSent"),
      description: i18n.t("thread:terminal.inputNotSentHint"),
      variant: "error",
    });
  }

  focus(): void {
    this.term?.focus();
  }

  fit(): void {
    this.fitNow();
  }

  findNext(query: string): void {
    if (query) this.searchAddon?.findNext(query);
  }

  findPrevious(query: string): void {
    if (query) this.searchAddon?.findPrevious(query);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    for (const dispose of this.disposers) dispose();
    this.disposers = [];
    this.resizeObserver?.disconnect();
    this.themeObserver?.disconnect();
    this.mediaQuery?.removeEventListener("change", this.mediaListener ?? (() => undefined));
    if (this.resizeTimer) clearTimeout(this.resizeTimer);
    if (this.ackTimer) clearTimeout(this.ackTimer);
    if (this.inputTimer) clearTimeout(this.inputTimer);
    this.inputTimer = null;
    this.input = [];
    this.resizeObserver = null;
    this.themeObserver = null;

    this.pending = [];
    const client = this.client;
    const terminalId = this.terminalId;
    this.term?.dispose();
    this.term = null;
    // A borrowed terminal outlives its view (a remount re-attaches; its tab
    // closes it explicitly), but this connection stops viewing it once no
    // view on it is left, so the daemon can close it when nobody looks and
    // its old viewport no longer sizes it.
    if (client && terminalId && this.borrowed) {
      if (releaseView(client, terminalId) === 0) detach(client, terminalId);
    } else if (client && terminalId) {
      void client
        .request({ type: "terminal_close", terminal_id: terminalId })
        .catch(() => undefined);
    }
  }

  /** Registers an xterm disposable with the same lifetime as the controller. */
  private track(disposable: { dispose: () => void }): void {
    this.disposers.push(() => disposable.dispose());
  }

  private bindInput(term: Terminal): void {
    // Parser hooks note every query xterm is about to answer; the next data
    // chunk of that shape is the answer, and everything else is user input.
    for (const disposable of registerTerminalQueryHooks(term.parser, this.queryTracker)) {
      this.track(disposable);
    }
    this.track(
      term.onData((data) => {
        // A snapshot that turns focus reporting back on makes xterm report
        // its focus; the program got that report when it set the mode, from
        // the viewer that saw it (ADR-197).
        if ((data === "\x1b[I" || data === "\x1b[O") && this.queryTracker.parsingSnapshot()) {
          return;
        }
        this.send(data, this.queryTracker.takeReply(data));
      }),
    );
    // Legacy (X10/normal) mouse reports carry bytes past 0x7f that are not
    // UTF-8: xterm hands them over one char per byte, and they must reach the
    // PTY byte for byte.
    this.track(
      term.onBinary((data) => {
        this.sendBytes(Uint8Array.from(data, (char) => char.charCodeAt(0) & 0xff));
      }),
    );
    this.track(
      term.onTitleChange((title) => {
        if (title.trim()) this.onTitle?.(title.trim());
      }),
    );
    term.attachCustomKeyEventHandler((event) => {
      // The way out of xterm, which keeps Tab and Shift+Tab for the shell:
      // the app's "focus terminal controls" chord, or Shift+Tab while that
      // has no chord.
      if (leavesTerminal(event)) return false;
      if (event.type !== "keydown") return true;
      const modifier = event.metaKey || event.ctrlKey;
      const key = event.key.toLowerCase();
      if (modifier && key === "c" && term.hasSelection()) {
        const selection = term.getSelection();
        void navigator.clipboard?.writeText(selection);
        return false;
      }
      if (modifier && key === "v") {
        void navigator.clipboard
          ?.readText()
          .then((text) => {
            if (text) this.paste(text);
          })
          .catch(() => undefined);
        return false;
      }
      return true;
    });
  }

  private bindBinary(): void {
    if (!this.client) return;
    this.disposers.push(
      this.client.onBinary((data) => {
        const frame = decodeBinaryFrame(data);
        if (!frame) return;
        if (!this.tracker) {
          if (this.status.phase !== "exited") this.hold(frame);
          return;
        }
        this.applyFrame(frame);
        if (this.pendingAttach) this.finishAttach();
      }),
    );
  }

  /**
   * Holds a frame that arrived before the attach. The socket carries every
   * binary stream (other terminals, attachments), so only this terminal's
   * output is held, and only while the open can still succeed.
   */
  private hold(frame: BinaryFrame): void {
    if (this.disposed || this.failed) return;
    if (
      frame.kind !== BinaryKind.PtyOutput &&
      frame.kind !== BinaryKind.PtySnapshot &&
      frame.kind !== BinaryKind.PtySnapshotPart
    ) {
      return;
    }
    // Before the open answers, the stream id is not known yet.
    if (this.status.phase === "opening" && this.streamId !== 0 && frame.streamId !== this.streamId)
      return;
    this.pending.push(frame);
    if (this.pending.length > PENDING_FRAMES_MAX) {
      this.pending.splice(0, this.pending.length - PENDING_FRAMES_MAX);
    }
  }

  private bindTerminalEvents(): void {
    if (!this.client) return;
    this.disposers.push(
      this.client.onTerminalEvent((notice) => {
        if (notice.terminal_id !== this.terminalId) return;
        // An ordered notice can arrive while its preceding frames are still
        // held for the attach reply. Draw those before the exit line.
        if (!this.tracker || this.pendingAttach) this.exit = notice.exit;
        else this.noteExit(notice.exit);
      }),
    );
  }

  private noteExit(exit: TerminalExit): void {
    if (this.status.phase === "exited") return;
    this.liveStatus = null;
    this.setStdin(false);
    this.cancelInputRetry();
    this.input = [];
    this.pasteEndOwed = false;
    this.exit = exit;
    this.writeExitLine(exit);
    this.emit({
      phase: "exited",
      message: exit.signal
        ? i18n.t("thread:terminal.exitedSignal", { signal: exit.signal })
        : i18n.t("thread:terminal.exitedStatus", { status: exit.status }),
      exit,
    });
  }

  private writeExitLine(exit: TerminalExit): void {
    const suffix = exit.signal ? `signal ${exit.signal}` : `status ${exit.status}`;
    this.term?.write(`\r\n\u001b[38;5;244m[process exited with ${suffix}]\u001b[0m\r\n`);
  }

  private bindTheme(): void {
    const refresh = () => {
      if (this.term) this.term.options.theme = currentTerminalTheme();
    };
    const observer = new MutationObserver(refresh);
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "data-terminal-theme", "data-palette-rev"],
    });
    this.themeObserver = observer;

    this.mediaQuery = window.matchMedia?.("(prefers-color-scheme: dark)") ?? null;
    if (this.mediaQuery) {
      this.mediaListener = refresh;
      this.mediaQuery.addEventListener("change", refresh);
    }
  }

  private observeSize(): void {
    if (!this.element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (this.disposed) return;
      window.requestAnimationFrame(() => this.fitNow());
    });
    observer.observe(this.element);
    this.resizeObserver = observer;
    const resizeDisposable = this.term?.onResize(() => {
      this.reportDimensions();
      this.scheduleResize();
    });
    if (resizeDisposable) this.track(resizeDisposable);
  }

  private fitNow(): void {
    const element = this.element;
    if (!element || element.clientWidth < 24 || element.clientHeight < 24) return;
    try {
      this.fitAddon?.fit();
      this.reportDimensions();
    } catch {
      // A hidden or zero-sized container rejects fit; the next resize retries.
    }
  }

  private reportDimensions(): void {
    const term = this.term;
    if (!term || this.disposed) return;
    this.onDimensions?.({ cols: term.cols, rows: term.rows });
  }

  private scheduleResize(): void {
    if (this.disposed || !this.client || !this.terminalId) return;
    this.resizePending = true;
    if (this.status.phase !== "attached") return;
    if (this.resizeTimer) clearTimeout(this.resizeTimer);
    this.resizeTimer = setTimeout(() => {
      this.resizeTimer = null;
      this.sendResize(false);
    }, RESIZE_DEBOUNCE_MS);
  }

  /** Both attach and resize carry the latest grid. */
  private consumeResize(): void {
    this.resizePending = false;
    if (this.resizeTimer) clearTimeout(this.resizeTimer);
    this.resizeTimer = null;
  }

  /**
   * Sends the current grid. A failed resize is sent once more with the grid
   * as it is then, unless a newer resize replaced it. Changes while paused
   * are folded into the next attach or flushed when the viewer resumes.
   */
  private sendResize(retry: boolean): void {
    const term = this.term;
    const client = this.client;
    if (this.disposed || !client || !this.terminalId || !term) return;
    if (this.status.phase !== "attached") {
      this.resizePending = true;
      return;
    }
    this.consumeResize();
    const generation = ++this.resizeGeneration;
    void client
      .request({
        type: "terminal_resize",
        terminal_id: this.terminalId,
        cols: Math.max(term.cols, 2),
        rows: Math.max(term.rows, 1),
      })
      .catch(() => {
        if (retry || generation !== this.resizeGeneration || this.resizeTimer) return;
        this.sendResize(true);
      });
  }

  /**
   * Follows the connection once attached (#29696, #18444). The daemon drops a
   * connection's viewers when it closes, so a new connection must attach
   * again or the terminal freezes: no output, and input refused. A secure
   * session that kept its daemon connection (degraded, then online) is still
   * a viewer and only leaves the reconnecting state.
   */
  private bindConnection(client: ReinClient): void {
    this.disposers.push(
      client.onSessionEnd(() => {
        // Both a socket close and an in-place secure resume report degraded
        // then online. Only a session end invalidates the existing viewer.
        this.attachGeneration++;
        this.clearViewer();
        this.liveStatus = null;
        if (this.status.phase === "attached" || this.status.phase === "opening") this.pauseInput();
        // The old session may have lost the prefix. Never replay the tail
        // or the keys behind it (such as Enter) on a new connection.
        if (this.input[0]?.sent) this.dropInput();
      }),
      client.onStatus(({ status }) => {
        if (this.disposed) return;
        if (status !== "online" && this.status.phase === "attached") {
          this.liveStatus = this.status;
          this.pauseInput();
        } else if (status === "online" && this.liveStatus) {
          this.resumeViewer(this.liveStatus);
        }
      }),
      client.onReady(() => {
        // A hello (including replayReady) replaces the daemon's viewer.
        if (this.status.phase === "attached" || this.status.phase === "reconnecting") {
          void this.attach(false);
        }
      }),
    );
  }

  private pauseInput(): void {
    this.setStdin(false);
    this.cancelInputRetry();
    this.emit({ phase: "reconnecting", message: i18n.t("thread:terminal.reconnecting") });
  }

  private resumeViewer(status: TerminalStatus): void {
    this.liveStatus = null;
    this.setStdin(true);
    this.emit(status);
    if (this.resizePending) this.sendResize(false);
    this.pumpInput();
  }

  /** A known shell must survive Try again. Only a failed open needs a fresh controller. */
  retryAttach(): boolean {
    if (!this.terminalId || this.disposed) return false;
    if (this.status.phase === "error") void this.attach(false);
    return true;
  }

  private clearViewer(): void {
    this.tracker = null;
    this.pendingAttach = null;
    this.snapshotParts.clear();
    this.pending = [];
    if (this.status.phase !== "exited") this.exit = null;
  }

  private async attach(initial: boolean): Promise<void> {
    const client = this.client;
    const term = this.term;
    if (this.disposed || !client || !term || !this.terminalId) return;
    const generation = ++this.attachGeneration;
    this.liveStatus = null;
    this.failed = false;
    if (!initial) {
      if (this.status.phase !== "reconnecting") this.pauseInput();
      // Hold output until the new viewer's snapshot says where it starts.
      this.clearViewer();
    }
    try {
      this.consumeResize();
      this.resizeGeneration++;
      const attached = await client.request({
        type: "terminal_attach",
        terminal_id: this.terminalId,
        cols: Math.max(term.cols, 2),
        rows: Math.max(term.rows, 1),
        reply_positions_v2: true,
        snapshot_parts: true,
      });
      if (generation !== this.attachGeneration) return;
      if (this.disposed) {
        if (this.borrowed && !borrowedViewCount(client, this.terminalId)) {
          detach(client, this.terminalId);
        }
        return;
      }
      this.streamId = attached.terminal.stream_id;
      this.tracker = new AckTracker(attached.start_seq);
      if (this.borrowed) this.onShell?.(attached.terminal.shell);
      this.pendingAttach = {
        initial,
        shell: attached.terminal.shell,
        snapshotSeq: attached.snapshot_follows ? attached.start_seq : null,
      };
      this.exit ??= attached.terminal.exit;
      if (attached.snapshot_follows) {
        this.setStdin(false);
      } else if (!initial || attached.snapshot) {
        // Drawn like a resync: the snapshot replaces the screen kept
        // meanwhile. A first attach goes through the query tracker too: the
        // snapshot may end inside a query the next chunk completes, and the
        // answer must be named the way the other viewers name it.
        const snapshot = new TextEncoder().encode(attached.snapshot);
        if (!initial) term.reset();
        this.queryTracker.resetAt(attached.start_seq);
        this.queryTracker.beginChunk(attached.start_seq, snapshot);
        term.write(snapshot, () => {
          this.queryTracker.endChunk();
          this.scheduleAck();
        });
      }
      const queued = this.pending.splice(0);
      for (const frame of queued) this.applyFrame(frame);
      this.finishAttach();
    } catch (error) {
      if (generation !== this.attachGeneration || this.disposed) return;
      this.pending = [];
      if (isNotFound(error)) {
        this.closedWhileAway();
        return;
      }
      this.setStdin(false);
      if (this.input.length) this.dropInput();
      this.failed = true;
      this.fail(error);
    }
  }

  private finishAttach(): void {
    const attach = this.pendingAttach;
    if (!attach || attach.snapshotSeq !== null) return;
    this.pendingAttach = null;
    if (attach.initial) this.term?.focus();
    const status = { phase: "attached", message: attach.shell } as const;
    if (this.exit) this.noteExit(this.exit);
    else if (this.client?.getSnapshot().status === "online") this.resumeViewer(status);
    else {
      this.liveStatus = status;
      if (attach.initial) this.pauseInput();
    }
  }

  /** The terminal ended while this view was away (#18444). */
  private closedWhileAway(): void {
    this.liveStatus = null;
    this.failed = true;
    this.input = [];
    this.pasteEndOwed = false;
    this.setStdin(false);
    this.emit({
      phase: "closed",
      message: i18n.t("thread:terminal.closedAway"),
      hint: i18n.t("thread:terminal.closeHint"),
    });
  }

  private setStdin(enabled: boolean): void {
    if (this.term) this.term.options.disableStdin = !enabled;
  }

  private applyFrame(received: NonNullable<ReturnType<typeof decodeBinaryFrame>>): void {
    const term = this.term;
    if (!term || !this.tracker || received.streamId !== this.streamId) return;

    const expected = this.pendingAttach?.snapshotSeq ?? null;
    // Another view on this connection can replace the viewer mid-transfer.
    // Its snapshot also covers this attach, but queued output never does.
    // The assembler only switches sequences at the start of a new snapshot.
    if (
      expected !== null &&
      (received.kind !== BinaryKind.PtySnapshotPart || received.seq < expected)
    )
      return;

    let frame = received;
    if (received.kind === BinaryKind.PtySnapshotPart) {
      // A large snapshot comes in parts (ADR-192); it applies exactly like a
      // one-frame snapshot once the last part is in.
      if (expected === null && received.seq <= this.tracker.position) return;
      const payload = this.snapshotParts.accept(received);
      if (!payload) return;
      frame = { ...received, kind: BinaryKind.PtySnapshot, payload };
    }

    if (frame.kind === BinaryKind.PtyOutput) {
      if (frame.seq <= this.tracker.position) return;
      // Queries in this chunk are only answerable while it is being parsed:
      // once xterm is done, anything it did not answer has missed its chance
      // and a later answer-shaped paste must stay input. The tracker also
      // remembers which chunk is being parsed, so an answer names the output
      // position the daemon uses to keep one answer per query.
      const mark = this.queryTracker.mark();
      this.queryTracker.beginChunk(frame.seq, frame.payload);
      term.write(frame.payload, () => {
        this.queryTracker.settle(mark);
        this.queryTracker.endChunk();
        this.tracker?.applied(frame.seq);
        this.scheduleAck();
      });
      return;
    }

    if (frame.kind === BinaryKind.PtySnapshot) {
      if (expected === null && frame.seq <= this.tracker.position) return;
      if (this.pendingAttach) this.pendingAttach.snapshotSeq = null;
      term.reset();
      this.tracker.reset(frame.seq);
      // xterm's reset keeps its parser state and its UTF-8 decoder, so the
      // snapshot's bytes continue an escape or a split character that was
      // open before it; the tracker keeps the same state. The clear waits for
      // the snapshot chunk to start parsing: xterm parses queued writes later,
      // and an output chunk applied just before this snapshot must still name
      // its answers by its own seq.
      this.queryTracker.resetAt(frame.seq);
      this.queryTracker.beginChunk(frame.seq, frame.payload);
      // Snapshot bytes go to xterm as bytes, not through a fresh decoder, so a
      // character split across the boundary reaches the parser whole.
      term.write(frame.payload, () => {
        this.queryTracker.endChunk();
        this.scheduleAck();
      });
      // A late resync clears the exit line. Queue it again after the screen.
      if (this.status.phase === "exited" && this.exit) this.writeExitLine(this.exit);
    }
  }

  private scheduleAck(): void {
    if (this.ackTimer || !this.client) return;
    this.ackTimer = setTimeout(() => {
      this.ackTimer = null;
      const upTo = this.tracker?.takeAck();
      if (upTo == null || !this.client || !this.terminalId) return;
      void this.client
        .request({ type: "terminal_ack", terminal_id: this.terminalId, up_to_chunk: upTo })
        .catch(() => undefined);
    }, 0);
  }

  private emit(status: TerminalStatus): void {
    this.status = status;
    this.onStatus?.(status);
  }

  private fail(error: unknown): void {
    const proto = error instanceof ReinRequestError ? error.proto : null;
    if (this.streamId === 0 && this.terminalId === "") {
      this.emit({
        phase: "error",
        message:
          proto?.message ??
          (error instanceof Error ? error.message : i18n.t("thread:terminal.failed")),
        hint: proto?.hint ?? i18n.t("thread:terminal.failedHint"),
      });
      return;
    }
    this.emit({
      phase: "error",
      message: proto?.message ?? i18n.t("thread:terminal.streamFailed"),
      hint: proto?.hint ?? i18n.t("thread:terminal.closeHint"),
    });
  }

  get currentStatus(): TerminalStatus {
    return this.status;
  }
}
