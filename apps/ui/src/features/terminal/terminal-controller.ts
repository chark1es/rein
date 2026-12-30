import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import { type ILinkProvider, Terminal } from "@xterm/xterm";

import type { TerminalExit } from "@/gen";
import {
  AckTracker,
  BINARY_HEADER_LEN,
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
import { pasteCancelled, TerminalClipboard } from "./terminal-clipboard";
import { controlCode, terminalKeyAction, terminalPlatform } from "./terminal-keys";
import type { TerminalQueryReply } from "./terminal-reply";
import { registerTerminalQueryHooks, TerminalQueryTracker } from "./terminal-reply";
import { TERMINAL_UNICODE } from "./terminal-width";
import { currentTerminalTheme, isDarkTheme } from "./theme";
import { bindTouchScroll } from "./touch-scroll";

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

/** Selected output, and where on the page its last character ends. */
export type TerminalSelection = { text: string; left: number; bottom: number };

/** Which match find is on, counted from 0 (-1 past the counted ones), of how many. */
export type TerminalFindResults = { index: number; total: number };

export type TerminalControllerOptions = {
  client: ReinClient;
  threadId: string | null;
  host: string;
  cwd: string;
  element: HTMLElement;
  /** Shell to spawn; omitted or `null` opens the host default. */
  shell?: TerminalShellChoice | null;
  /**
   * A terminal that is already running (one this thread left open, or a
   * project action's, ADR-147): the view attaches to it instead of opening a
   * shell.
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
  /** The terminal's id, once it is open or attached. */
  onTerminal?: (terminalId: string) => void;
  /** A web link in the output was clicked: a printed URL, or an OSC 8 one. */
  onLink?: (uri: string, event: MouseEvent) => void;
  /** Links to files in the output. */
  fileLinks?: (term: Terminal) => ILinkProvider;
  /** The selection, once it is made and while it is on screen; else `null`. */
  onSelection?: (selection: TerminalSelection | null) => void;
  /** The chord for the terminal's own find was pressed. */
  onFind?: () => void;
  onFindResults?: (results: TerminalFindResults | null) => void;
  /** The phone's Ctrl key was used up by a character. */
  onCtrlUsed?: () => void;
  /** Keep the output where a screen reader finds it. */
  screenReader?: boolean;
};

const RESIZE_DEBOUNCE_MS = 120;

/**
 * Target PTY input frame size. A bigger paste goes out as several frames in
 * order: the paired transport refuses a frame over 512 KiB, and smaller
 * frames let the send window drain between them.
 */
export const INPUT_CHUNK_BYTES = 32 * 1024;

/** How long input waits for a full send window before it is given up. */
const INPUT_BUSY_LIMIT_MS = 10_000;
const INPUT_RETRY_MS = 50;
const PASTE_ABORT_RETRY_MS = 250;
/** The daemon holds the entire paste under its input queue's 1 MiB limit.
 * Older daemons need one atomic frame, including on a paired connection. */
const PASTE_BYTES = 1024 * 1024;
const LEGACY_PASTE_BYTES = 512 * 1024 - BINARY_HEADER_LEN;

// With hello.terminal_paste, bits 1–3 of non-reply input name the part
// and the remaining high bits identify one paste on this connection.
const PASTE_BEGIN = 2;
const PASTE_MORE = 4;
const PASTE_LAST = 6;
const PASTE_ABORT = 8;
const PASTE_SINGLE_ACK = 10;
const PASTE_LAST_ACK = 12;
let nextPasteId = 0;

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
  pasted: boolean;
  /** The flag word for the frame (a marked query answer, or 0). */
  seq: number;
  /** The same bytes as the chunks, for an older daemon on reconnect. */
  bytes: Uint8Array;
  /** Nonzero once the daemon has reserved this paste's place (ADR-307). */
  paste: number;
  started: number;
  /** Chunks already sent. */
  sent: number;
};

/** A paste that typing got out behind counts as written after this. A guess: the daemon does not say. */
const PASTE_WRITTEN_AFTER_MS = 30_000;

const isPaste = (item: InputItem): boolean => !item.seq && (item.pasted || item.chunks.length > 1);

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
 * Live views of terminals, per client. A connection is one viewer of a
 * terminal however many views show it, so it detaches only when the last one
 * goes.
 */
const liveViews = new WeakMap<object, Map<string, number>>();

function viewCount(client: object, terminalId: string): number {
  return liveViews.get(client)?.get(terminalId) ?? 0;
}

function addView(client: object, terminalId: string): void {
  let views = liveViews.get(client);
  if (!views) {
    views = new Map();
    liveViews.set(client, views);
  }
  views.set(terminalId, (views.get(terminalId) ?? 0) + 1);
}

function releaseView(client: object, terminalId: string): number {
  const views = liveViews.get(client);
  const left = Math.max((views?.get(terminalId) ?? 0) - 1, 0);
  if (left === 0) views?.delete(terminalId);
  else views?.set(terminalId, left);
  return left;
}

function detach(client: TerminalControllerOptions["client"], terminalId: string): void {
  // An older daemon has no detach; its viewer goes when the socket closes.
  void client.request({ type: "terminal_detach", terminal_id: terminalId }).catch(() => undefined);
}

/** Ends a terminal and whatever runs in it, for every device that views it. */
export function closeTerminal(
  client: TerminalControllerOptions["client"],
  terminalId: string,
): void {
  void client.request({ type: "terminal_close", terminal_id: terminalId }).catch((error) => {
    if (!isNotFound(error)) endUnconfirmed();
  });
}

function endUnconfirmed(): void {
  pushToast({ title: i18n.t("thread:terminal.endUnconfirmed"), variant: "error" });
}

/** Find's highlights: xterm takes only `#rrggbb`. */
function findColors() {
  const dark = isDarkTheme();
  const match = dark ? "#5c4a1c" : "#f8e2a8";
  const active = dark ? "#96701a" : "#f0bc4e";
  return {
    matchBackground: match,
    matchOverviewRuler: match,
    activeMatchBackground: active,
    activeMatchColorOverviewRuler: active,
  };
}

export class TerminalController {
  readonly clipboard = new TerminalClipboard(
    (text) => this.paste(text),
    () => this.reservePaste(),
    () => (this.reading?.length ?? 0) > 0,
  );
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
  /** The person closed the terminal, so there is no view left to detach. */
  private closed = false;
  private onStatus: ((status: TerminalStatus) => void) | undefined;
  private onShell: ((shell: string) => void) | undefined;
  private onTitle: ((title: string) => void) | undefined;
  private onDimensions: ((dimensions: { cols: number; rows: number }) => void) | undefined;
  private onSelection: TerminalControllerOptions["onSelection"];
  private onFind: TerminalControllerOptions["onFind"];
  private onFindResults: TerminalControllerOptions["onFindResults"];
  private onCtrlUsed: TerminalControllerOptions["onCtrlUsed"];
  /** The phone's Ctrl key waits for the next character. */
  private ctrlArmed = false;
  /** A selection was reported and follows the screen until it goes. */
  private selectionShown = false;
  private status: TerminalStatus = { phase: "opening" };
  /** Answers xterm owes the program since the last data chunk. */
  private readonly queryTracker = new TerminalQueryTracker();
  /** Input not yet sent, oldest first; keystrokes wait behind a paste. */
  private input: InputItem[] = [];
  private inputTimer: ReturnType<typeof setTimeout> | null = null;
  private inputBusySince: number | null = null;
  /** Release a refused paste before sending another key. */
  private pasteAbort: number | null = null;
  /** When a whole paste last went out to this viewer. That it was taken does not say it was written. */
  private pasteSentAt: number | null = null;
  /** No typing went out after that paste: what is typed since is held up behind it. */
  private pasteIsLast = false;
  private pasting = false;
  private reading: InputItem[] | null = null;
  private confirmation: {
    seq: number;
    held: InputItem[];
    timer: ReturnType<typeof setTimeout>;
  } | null = null;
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
    this.onSelection = options.onSelection;
    this.onFind = options.onFind;
    this.onFindResults = options.onFindResults;
    this.onCtrlUsed = options.onCtrlUsed;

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
      screenReaderMode: options.screenReader ?? false,
      // OSC 8 links; xterm passes on web addresses only.
      linkHandler: { activate: (event, uri) => options.onLink?.(uri, event) },
      // For the Unicode version below and find's highlights.
      allowProposedApi: true,
    });
    this.term = term;
    term.unicode.register(TERMINAL_UNICODE);
    term.unicode.activeVersion = TERMINAL_UNICODE.version;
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
    term.loadAddon(new WebLinksAddon((event, uri) => options.onLink?.(uri, event)));
    if (options.fileLinks) this.track(term.registerLinkProvider(options.fileLinks(term)));
    const search = new SearchAddon();
    term.loadAddon(search);
    this.searchAddon = search;
    this.track(
      search.onDidChangeResults(({ resultIndex, resultCount }) =>
        this.onFindResults?.({ index: resultIndex, total: resultCount }),
      ),
    );

    this.disposers.push(this.clipboard.bind(options.element));
    this.bindInput(term);
    this.bindSelection(term);
    this.bindTouch(term, options.element);
    this.bindBinary();
    this.bindTerminalEvents();
    this.bindTheme();
    this.observeSize();
    this.fitNow();

    try {
      const cols = Math.max(term.cols, 2);
      const rows = Math.max(term.rows, 1);
      if (options.attachTo) {
        this.terminalId = options.attachTo;
        addView(options.client, options.attachTo);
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
        // The shell is already listed on the daemon. Another device can
        // have joined it before we even learn its id. Only a confirmed
        // tab close may end it; otherwise normal idle cleanup applies.
        if (this.closed) closeTerminal(options.client, opened.terminal.terminal_id);
        if (this.disposed || this.closed) return;
        this.terminalId = opened.terminal.terminal_id;
        addView(options.client, this.terminalId);
        this.streamId = opened.terminal.stream_id;
        // Frames of another stream were held before this one was known.
        this.pending = this.pending.filter((frame) => frame.streamId === this.streamId);
      }

      options.onTerminal?.(this.terminalId);
      // From here on even the first attach can recover without replacing the shell.
      this.bindConnection(options.client);
      await this.attach(true);
    } catch (error) {
      this.pending = [];
      if (this.closed && !this.terminalId) endUnconfirmed();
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
    if (data === "\x03" && !reply) this.interruptPaste();
    if (!this.client || this.streamId === 0) return;
    const seq =
      reply === null
        ? 0
        : reply.position > 0
          ? ptyInputReplySeq(reply.position, reply.ordinal)
          : PTY_INPUT_REPLY;
    this.enqueueInput(new TextEncoder().encode(data), seq);
  }

  /**
   * Pastes text the way xterm does: wrapped in bracketed-paste markers when
   * the program asked for them, with line endings the program expects.
   */
  paste(text: string): void {
    // Let xterm add its own bracket pair only after stripping control
    // characters from the body, including ESC, DEL and C1 CSI.
    const clean = text.replace(/\p{Cc}/gu, (ch) =>
      ch === "\n" || ch === "\r" || ch === "\t" ? ch : "",
    );
    if (clean !== text) pushToast({ title: i18n.t("thread:terminal.pasteCleaned") });
    if (!clean) return;
    // xterm silently ignores paste when stdin is disabled.
    if (this.term?.options.disableStdin) this.notSent();
    else if (this.term) {
      // One pasted character is not a key for the armed Ctrl.
      const armed = this.ctrlArmed;
      this.ctrlArmed = false;
      try {
        this.pasting = true;
        this.term.paste(clean);
      } finally {
        this.pasting = false;
        this.ctrlArmed = armed;
      }
    } else this.send(clean);
  }

  /** Arms or disarms the phone's Ctrl key for the next character typed. */
  armCtrl(armed: boolean): void {
    this.ctrlArmed = armed;
  }

  /** Sends an arrow key as xterm would, in the mode the program asked for. */
  sendArrow(direction: "A" | "B" | "C" | "D", ctrl: boolean): void {
    const application = this.term?.modes.applicationCursorKeysMode ?? false;
    this.send(ctrl ? `\u001b[1;5${direction}` : `\u001b${application ? "O" : "["}${direction}`);
  }

  /** Typed input, with the armed Ctrl applied to a single character. */
  private sendTyped(data: string): void {
    if (!this.ctrlArmed) {
      this.send(data);
      return;
    }
    this.ctrlArmed = false;
    this.onCtrlUsed?.();
    this.send(controlCode(data) ?? data);
  }

  /** Sends raw bytes, such as a legacy mouse report, exactly as given. */
  private sendBytes(bytes: Uint8Array): void {
    if (!this.client || this.streamId === 0) return;
    this.enqueueInput(bytes, 0);
  }

  /** Hold keys from the gesture, even while the browser decides who will paste. */
  private reservePaste(): (text: string | null) => void {
    const held: InputItem[] = [];
    this.reading = held;
    return (text) => {
      // Collect xterm's synchronous, bracketed input before releasing any
      // keys. A refused paste produces no item, so discard its keys too.
      const paste: InputItem[] = [];
      this.reading = paste;
      try {
        if (text) this.paste(text);
      } finally {
        this.reading = null;
      }
      if (text === null || (text && !paste.length)) return;
      const queue = this.confirmation?.held ?? this.input;
      queue.push(...paste, ...held);
      this.pumpInput();
    };
  }

  /** Queues input behind anything still going out, and sends what it can. */
  private enqueueInput(bytes: Uint8Array, seq: number): void {
    if (bytes.length === 0) return;
    if (
      this.status.phase === "reconnecting" ||
      this.status.phase === "closed" ||
      this.status.phase === "exited" ||
      this.status.phase === "error"
    ) {
      // Nobody is attached to write it: say so rather than lose it quietly.
      this.notSent();
      return;
    }
    if (!seq && bytes.length > (this.client?.terminalPaste ? PASTE_BYTES : LEGACY_PASTE_BYTES)) {
      this.tooLarge();
      return;
    }
    // A new key can wake a waiting abort immediately.
    if (this.pasteAbort !== null && !this.input.length && this.inputTimer) {
      clearTimeout(this.inputTimer);
      this.inputTimer = null;
    }
    const chunks = splitUtf8(bytes, INPUT_CHUNK_BYTES);
    const item = { bytes, chunks, seq, sent: 0, paste: 0, started: 0, pasted: this.pasting };
    const held = this.reading ?? this.confirmation?.held;
    if (!seq && held) {
      held.push(item);
      return;
    }
    this.input.push(item);
    this.pumpInput();
  }

  /** Sends queued input in order until it is all out or the window is full. */
  private pumpInput(): void {
    if (this.inputTimer || this.disposed || this.status.phase !== "attached") return;
    const stuck = this.sendQueued();
    if (stuck && this.pasteAbort !== null && !this.input.length) {
      this.retryInputAfter(PASTE_ABORT_RETRY_MS);
    } else if (stuck === "busy") this.waitForWindow();
    else if (stuck === "failed") this.dropInput();
  }

  /** Sends what it can; says why it stopped short, or null when all is out. */
  private sendQueued(): "busy" | "failed" | null {
    if (this.pasteAbort !== null) {
      const result = this.sendFrame(new Uint8Array(), this.pasteAbort);
      if (result !== "sent") return result;
      this.pasteAbort = null;
      this.inputBusySince = null;
    }
    for (let item = this.input[0]; item; item = this.input[0]) {
      // An older peer cannot discard the prefix on disconnect. Only
      // hand it a whole paste, or refuse it before sending any bytes.
      if (!item.sent && !item.seq && !this.client?.terminalPaste) {
        if (item.bytes.length > LEGACY_PASTE_BYTES) {
          this.input = [];
          this.inputBusySince = null;
          this.tooLarge();
          return null;
        }
        const result = this.sendFrame(item.bytes, 0);
        if (result !== "sent") return result;
        this.noteSent(item);
        this.inputBusySince = null;
        this.input.shift();
        continue;
      }
      const chunk = item.chunks[item.sent];
      if (chunk) {
        const confirm = this.client?.terminalPasteAck && !item.seq;
        if (!item.sent && !item.seq && (item.chunks.length > 1 || (confirm && item.pasted))) {
          item.paste = ++nextPasteId * 16;
        }
        let seq = item.seq;
        if (item.paste) {
          // A long pause may have expired the daemon's slot. Never send
          // Enter behind a tail the daemon will refuse.
          if (item.sent && Date.now() - item.started >= INPUT_BUSY_LIMIT_MS) return "failed";
          const last = item.sent + 1 === item.chunks.length;
          if (last && confirm) {
            seq = item.paste + (item.sent === 0 ? PASTE_SINGLE_ACK : PASTE_LAST_ACK);
          } else {
            seq = item.paste + (item.sent === 0 ? PASTE_BEGIN : last ? PASTE_LAST : PASTE_MORE);
          }
        }
        const result = this.sendFrame(chunk, seq);
        if (result !== "sent") return result;
        if (item.paste && !item.sent) item.started = Date.now();
        this.inputBusySince = null;
        item.sent += 1;
        if (item.sent === item.chunks.length) this.noteSent(item);
        if (item.paste && confirm && item.sent === item.chunks.length) {
          this.input.shift();
          // A query answer is independent of typing. Keep it moving
          // while this viewer waits for the daemon to accept the paste.
          const held = this.input.filter((queued) => !queued.seq);
          this.input = this.input.filter((queued) => queued.seq);
          const timer = setTimeout(() => this.finishPaste(false), 20_000);
          this.confirmation = { seq, held, timer };
          continue;
        }
      }
      if (item.sent >= item.chunks.length) this.input.shift();
    }
    return null;
  }

  /**
   * Only typing behind a paste makes it an older one. What the terminal reports by itself
   * (the focus, the pointer, an answer to a query) begins with Escape. So do the arrows
   * and other keys without a character, which then do not count either: the safe side.
   */
  private noteSent(item: InputItem): void {
    if (isPaste(item)) {
      this.pasteIsLast = true;
      this.pasteSentAt = Date.now();
    } else if (!item.seq && item.bytes[0] !== 0x1b) this.pasteIsLast = false;
  }

  private finishPaste(accepted: boolean): void {
    const pending = this.confirmation;
    if (!pending) return;
    clearTimeout(pending.timer);
    this.confirmation = null;
    if (!accepted) {
      if (this.reading) this.clipboard.cancel();
      pushToast({ title: i18n.t("thread:terminal.pasteUnconfirmed") });
      return;
    }
    this.input.push(...pending.held);
    this.pumpInput();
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

  /** Only the first item can have opened a reservation on the daemon. */
  private abortPartialPaste(): void {
    const first = this.input[0];
    if (first?.sent && first.paste) this.pasteAbort = first.paste + PASTE_ABORT;
  }

  /** Where the first paste that waits stands in the input, or -1. */
  private pasteStart(): number {
    return this.input.findIndex(isPaste);
  }

  /** Ctrl+C cancels a paste at any stage, including a full send window. */
  private interruptPaste(): void {
    if (this.reading) this.clipboard.cancel();
    this.finishPaste(false);
    const start = this.pasteStart();
    if (start < 0) return;
    this.cancelInputRetry();
    this.abortPartialPaste();
    // Keep earlier keystrokes and answers owed to the program. The next
    // pump sends any abort before the interrupt, without waiting for an ack.
    this.input = this.input.filter((item, index) => index < start || item.seq);
    pushToast(pasteCancelled());
  }

  /** Never send the rest of a refused paste or a queued Enter behind it. */
  private dropInput(): void {
    if (this.reading) this.clipboard.cancel();
    this.cancelInputRetry();
    this.abortPartialPaste();
    this.input = [];
    this.notSent();
    if (this.pasteAbort !== null && this.status.phase === "attached") {
      this.retryInputAfter(PASTE_ABORT_RETRY_MS);
    }
  }

  private tooLarge(): void {
    pushToast({
      title: i18n.t("thread:terminal.pasteTooLarge"),
      variant: "error",
    });
  }

  private notSent(): void {
    pushToast({
      title: i18n.t("thread:terminal.inputNotSent"),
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

  setScreenReader(on: boolean): void {
    if (this.term) this.term.options.screenReaderMode = on;
  }

  /** Finds the next match; while the query is being typed, the match may stay. */
  findNext(query: string, typing = false): void {
    if (query) {
      this.searchAddon?.findNext(query, { incremental: typing, decorations: findColors() });
    } else this.endFind();
  }

  findPrevious(query: string): void {
    if (query) this.searchAddon?.findPrevious(query, { decorations: findColors() });
  }

  clearSelection(): void {
    this.term?.clearSelection();
  }

  /** Takes find's highlights away. */
  endFind(): void {
    this.searchAddon?.clearDecorations();
    this.term?.clearSelection();
    this.onFindResults?.(null);
  }

  /** The person closed the terminal: ends it, here and on every other device. */
  close(): void {
    if (this.closed) return;
    this.clipboard.cancel();
    this.closed = true;
    // One still opening is closed when the daemon answers.
    if (this.client && this.terminalId) closeTerminal(this.client, this.terminalId);
    else if (this.status.phase !== "opening") endUnconfirmed();
  }

  dispose(): void {
    if (this.disposed) return;
    this.clipboard.cancel();
    this.disposed = true;
    this.finishPaste(false);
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
    // The terminal outlives its view (ADR-258): coming back attaches again,
    // and only `close` ends it. This connection stops viewing it once no view
    // on it is left, so its old viewport no longer sizes it and the daemon
    // can tell that nobody looks.
    if (client && terminalId && releaseView(client, terminalId) === 0 && !this.closed) {
      detach(client, terminalId);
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
        const reply = this.queryTracker.takeReply(data);
        if (reply === null) this.sendTyped(data);
        else this.send(data, reply);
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
    const platform = terminalPlatform();
    term.attachCustomKeyEventHandler((event) => {
      // The way out of xterm, which keeps Tab and Shift+Tab for the shell:
      // the app's "focus terminal controls" chord, or Shift+Tab while that
      // has no chord.
      if (leavesTerminal(event)) return false;
      if (event.type !== "keydown") return true;
      switch (terminalKeyAction(event, platform, term.hasSelection())) {
        case "copy":
          event.preventDefault();
          this.copySelection(term);
          return false;
        case "copyOnce":
          event.preventDefault();
          this.copySelection(term);
          term.clearSelection();
          return false;
        case "paste":
          // Keep the native event enabled. The clipboard handler passes
          // its filtered text to xterm once, with the program's brackets.
          if (platform !== "apple" && term.textarea && navigator.clipboard) {
            this.clipboard.start(term.element ?? term.textarea, term.textarea);
          }
          return false;
        case "find":
          event.preventDefault();
          this.onFind?.();
          return false;
        default:
          return true;
      }
    });
  }

  private copySelection(term: Terminal): void {
    const text = term.getSelection();
    if (!text) return;
    // A page without the clipboard API (plain http) can still copy through
    // the browser's own command.
    const command = () => {
      const onCopy = (event: ClipboardEvent) => {
        event.clipboardData?.setData("text/plain", text);
        event.preventDefault();
        event.stopImmediatePropagation();
      };
      document.addEventListener("copy", onCopy, { capture: true, once: true });
      document.execCommand("copy");
      document.removeEventListener("copy", onCopy, { capture: true });
    };
    if (navigator.clipboard) void navigator.clipboard.writeText(text).catch(command);
    else command();
  }

  /**
   * Reports the selection once it is made (xterm says so on mouseup), and
   * again where it is while the output moves under it.
   */
  private bindSelection(term: Terminal): void {
    if (!this.onSelection) return;
    const report = () => {
      const selection = this.selectionOnScreen(term);
      if (!selection && !this.selectionShown) return;
      this.selectionShown = selection !== null;
      this.onSelection?.(selection);
    };
    this.track(term.onSelectionChange(report));
    this.track(
      term.onRender(() => {
        if (this.selectionShown) report();
      }),
    );
  }

  private selectionOnScreen(term: Terminal): TerminalSelection | null {
    const text = term.getSelection();
    const range = term.getSelectionPosition();
    const screen = this.element?.querySelector(".xterm-screen")?.getBoundingClientRect();
    if (!text.trim() || !range || !screen) return null;
    const row = range.end.y - term.buffer.active.viewportY;
    if (row < 0 || row >= term.rows) return null;
    return {
      text,
      left: screen.left + (range.end.x * screen.width) / term.cols,
      bottom: screen.top + ((row + 1) * screen.height) / term.rows,
    };
  }

  /**
   * Scrolls with a finger. A program that tracks the mouse, or fills the
   * screen and keeps no scrollback, gets the wheel a mouse would send it.
   */
  private bindTouch(term: Terminal, element: HTMLElement): void {
    const lineHeight = () =>
      (element.querySelector(".xterm-screen")?.clientHeight ?? 0) / Math.max(term.rows, 1);
    this.disposers.push(
      bindTouchScroll(element, lineHeight, (lines, at) => {
        const program =
          term.modes.mouseTrackingMode !== "none" || term.buffer.active.type === "alternate";
        if (!program) {
          term.scrollLines(lines);
          return;
        }
        for (let sent = 0; sent < Math.abs(lines); sent += 1) {
          term.element?.dispatchEvent(
            new WheelEvent("wheel", {
              deltaY: Math.sign(lines),
              deltaMode: WheelEvent.DOM_DELTA_LINE,
              bubbles: true,
              cancelable: true,
              ...at,
            }),
          );
        }
      }),
    );
  }

  private bindBinary(): void {
    if (!this.client) return;
    this.disposers.push(
      this.client.onBinary((data) => {
        const frame = decodeBinaryFrame(data);
        if (!frame) return;
        if (frame.kind === BinaryKind.PtyPasteResult) {
          if (frame.streamId === this.streamId && frame.seq === this.confirmation?.seq) {
            this.finishPaste(frame.payload.length === 1 && frame.payload[0] === 1);
          }
          return;
        }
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
    this.pasteAbort = null;
    this.exit = exit;
    this.writeExitLine(exit);
    this.finishPaste(false);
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

    // The SDK accepts presses beside the handle, including on a panel.
    // Read the enclosing split's drag state before its document listener
    // clears it, then fit after the layout commit, before paint.
    const finish = (event: PointerEvent) => {
      if (!event.isPrimary || !this.element?.closest("[data-orientation][data-dragging]")) return;
      window.requestAnimationFrame(() => {
        if (this.disposed || !this.element?.clientWidth || !this.element.clientHeight) return;
        this.fitNow();
        if (this.resizePending && this.status.phase === "attached") this.sendResize(false);
      });
    };
    window.addEventListener("pointerup", finish, true);
    window.addEventListener("pointercancel", finish, true);
    this.disposers.push(() => {
      window.removeEventListener("pointerup", finish, true);
      window.removeEventListener("pointercancel", finish, true);
    });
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
        this.liveStatus = null;
        if (this.status.phase === "attached" || this.status.phase === "opening") this.pauseInput();
        this.clearViewer();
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
    this.finishPaste(false);
    // Even a fresh attach on this connection discards the old viewer's
    // paste slot. Never send its tail, an abort or a queued Enter to the
    // replacement: another program may be asking there by now. That goes for a
    // paste that waits, or is still read, as well. Keep the keys typed before one.
    // The daemon drops with the viewer what it had not written yet, also a paste it
    // took: whatever is typed and still here came after that one. A paste waits there for
    // as long as the program reads nothing, so it counts however old it is while no typing
    // got out behind it. Else one from long ago is written, and takes no typing with it.
    const mayWait =
      this.pasteSentAt !== null &&
      (this.pasteIsLast || Date.now() - this.pasteSentAt < PASTE_WRITTEN_AFTER_MS);
    const start = mayWait ? this.input.findIndex((item) => !item.seq) : this.pasteStart();
    this.pasteSentAt = null;
    this.pasteIsLast = false;
    if (this.input[0]?.sent) this.dropInput();
    else if (start >= 0 || this.reading) {
      if (this.reading) this.clipboard.cancel();
      this.input = this.input.filter((item, index) => start < 0 || index < start || item.seq);
      this.cancelInputRetry();
      if (start >= 0) this.notSent();
    }
    this.pasteAbort = null;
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
        if (!this.closed && !viewCount(client, this.terminalId)) {
          detach(client, this.terminalId);
        }
        return;
      }
      this.streamId = attached.terminal.stream_id;
      this.tracker = new AckTracker(attached.start_seq);
      if (initial) this.onShell?.(attached.terminal.shell);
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
    this.finishPaste(false);
    this.liveStatus = null;
    this.failed = true;
    this.input = [];
    this.pasteAbort = null;
    this.setStdin(false);
    this.emit({
      phase: "closed",
      message: i18n.t("thread:terminal.closedAway"),
      hint: i18n.t("thread:terminal.closeHint"),
    });
  }

  private setStdin(enabled: boolean): void {
    if (!enabled) this.clipboard.cancel();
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
