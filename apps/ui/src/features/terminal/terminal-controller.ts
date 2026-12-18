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
import { leavesTerminal } from "./focus-controls";
import type { TerminalQueryReply } from "./terminal-reply";
import { registerTerminalQueryHooks, TerminalQueryTracker } from "./terminal-reply";
import { currentTerminalTheme } from "./theme";

export type TerminalPhase = "opening" | "attached" | "exited" | "error" | "offline";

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

      const attached = await options.client.request({
        type: "terminal_attach",
        terminal_id: this.terminalId,
        cols: Math.max(term.cols, 2),
        rows: Math.max(term.rows, 1),
        reply_positions_v2: true,
        snapshot_parts: true,
      });
      if (this.disposed) {
        // The view went away while it attached: its detach may have reached
        // the daemon first, so stop viewing again now the attach landed.
        if (this.borrowed && !borrowedViewCount(options.client, this.terminalId)) {
          detach(options.client, this.terminalId);
        }
        return;
      }
      this.streamId = attached.terminal.stream_id;
      this.tracker = new AckTracker(attached.start_seq);
      term.write(attached.snapshot);
      if (this.borrowed) {
        this.pending = this.pending.filter((frame) => frame.streamId === this.streamId);
        this.onShell?.(attached.terminal.shell);
      }

      const queued = this.pending.splice(0);
      this.pending = [];
      for (const frame of queued) {
        if (frame) this.applyFrame(frame);
      }

      this.emit({ phase: "attached", message: attached.terminal.shell });
      // A command that already ended shows how, as a live exit would.
      if (attached.terminal.exit) this.noteExit(attached.terminal.exit);
      term.focus();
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
    const payload = new TextEncoder().encode(data);
    const seq =
      reply === null
        ? 0
        : reply.position > 0
          ? ptyInputReplySeq(reply.position, reply.ordinal)
          : PTY_INPUT_REPLY;
    try {
      this.client.sendBinary(
        encodeBinaryFrame({
          kind: BinaryKind.PtyInput,
          streamId: this.streamId,
          seq,
          payload,
        }),
      );
    } catch {
      // The socket closed between keystrokes; the offline overlay takes over.
    }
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
        this.send(data, this.queryTracker.takeReply(data));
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
            if (text) term.paste(text);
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
          this.hold(frame);
          return;
        }
        this.applyFrame(frame);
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
    if (this.streamId !== 0 && frame.streamId !== this.streamId) return;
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
        this.noteExit(notice.exit);
      }),
    );
  }

  private noteExit(exit: TerminalExit): void {
    if (this.status.phase === "exited") return;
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
    if (this.resizeTimer) clearTimeout(this.resizeTimer);
    this.resizeTimer = setTimeout(() => {
      this.resizeTimer = null;
      const term = this.term;
      if (this.disposed || !this.client || !this.terminalId || !term) return;
      void this.client
        .request({
          type: "terminal_resize",
          terminal_id: this.terminalId,
          cols: Math.max(term.cols, 2),
          rows: Math.max(term.rows, 1),
        })
        .catch(() => undefined);
    }, RESIZE_DEBOUNCE_MS);
  }

  private applyFrame(received: NonNullable<ReturnType<typeof decodeBinaryFrame>>): void {
    const term = this.term;
    if (!term || !this.tracker || received.streamId !== this.streamId) return;

    let frame = received;
    if (received.kind === BinaryKind.PtySnapshotPart) {
      // A large snapshot comes in parts (ADR-192); it applies exactly like a
      // one-frame snapshot once the last part is in.
      if (received.seq <= this.tracker.position) return;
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
      if (frame.seq <= this.tracker.position) return;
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
      // The reset cleared the exit line. A snapshot that lands after the exit
      // (the last part of an attach to a finished command, or a late resync)
      // shows it again; xterm parses writes in order, so it follows the screen.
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
