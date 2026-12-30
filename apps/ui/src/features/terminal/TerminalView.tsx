import { Toggle } from "@ui-sdk/react/toggle";
import { Toolbar, ToolbarButton } from "@ui-sdk/react/toolbar";
import {
  ArrowDownIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  ArrowUpIcon,
  CircleAlertIcon,
  MessageSquarePlusIcon,
  RefreshCwIcon,
  WifiOffIcon,
} from "lucide-react";
import {
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { useIsPhone } from "@/hooks/use-media-query";
import type { ReinClient } from "@/lib/client/client";
import { useKeybindingsVersion } from "@/lib/keybindings";
import { appendToComposer } from "@/lib/store/appStore";
import { useTerminalScreenReader } from "@/lib/terminalTheme";
import { cn } from "@/lib/utils";
import { focusControlsHint } from "./focus-controls";
import {
  TerminalController,
  type TerminalFindResults,
  type TerminalPhase,
  type TerminalSelection,
  type TerminalShellChoice,
  type TerminalStatus,
} from "./terminal-controller";
import { openTerminalLink, terminalFileLinks } from "./terminal-links";
import { terminalBlock } from "./terminal-quote";

/** Keycaps read the same in every language (docs/i18n.md). */
const KEYCAP = { esc: "Esc", tab: "Tab", ctrl: "Ctrl" } as const;

export function TerminalView({
  client,
  threadId,
  host,
  cwd,
  shell = null,
  attachTo = null,
  name = "",
  active,
  onShell,
  onPhase,
  onTitle,
  onController,
  onDimensions,
  onTerminal,
  onFind,
  onFindResults,
}: {
  client: ReinClient;
  threadId: string | null;
  host: string;
  cwd: string;
  /** Shell this session opens with; read when it (re)starts, never remounts it. */
  shell?: TerminalShellChoice | null;
  /** An existing terminal to attach to instead of opening one (ADR-147, ADR-258). */
  attachTo?: string | null;
  /** The terminal's name in its tab, for output added to the chat. */
  name?: string;
  active: boolean;
  /** The executable the daemon spawned. */
  onShell?: (shell: string) => void;
  /** The session's phase each time it changes (opening, attached, error…). */
  onPhase?: (phase: TerminalPhase) => void;
  /** A title the program set (OSC 0/2). */
  onTitle?: (title: string) => void;
  onController?: (controller: TerminalController | null) => void;
  onDimensions?: (dimensions: { cols: number; rows: number }) => void;
  /** The terminal's id once it is known, to come back to it later. */
  onTerminal?: (terminalId: string) => void;
  /** The find chord was pressed in the terminal. */
  onFind?: (() => void) | undefined;
  onFindResults?: (results: TerminalFindResults | null) => void;
}) {
  const viewRef = useRef<HTMLDivElement>(null);
  const surfaceRef = useRef<HTMLDivElement>(null);
  const controllerRef = useRef<TerminalController | null>(null);
  const shellRef = useRef(shell);
  shellRef.current = shell;
  const shellCallbackRef = useRef(onShell);
  shellCallbackRef.current = onShell;
  const phaseRef = useRef(onPhase);
  phaseRef.current = onPhase;
  const titleRef = useRef(onTitle);
  titleRef.current = onTitle;
  const controllerCallbackRef = useRef(onController);
  controllerCallbackRef.current = onController;
  const dimensionsRef = useRef(onDimensions);
  dimensionsRef.current = onDimensions;
  const terminalCallbackRef = useRef(onTerminal);
  terminalCallbackRef.current = onTerminal;
  const findRef = useRef(onFind);
  findRef.current = onFind;
  const findResultsRef = useRef(onFindResults);
  findResultsRef.current = onFindResults;
  // Only where a new shell starts; one already open stays where it is.
  const cwdRef = useRef(cwd);
  cwdRef.current = cwd;
  /** The terminal this view opened, which a new controller attaches to. */
  const openedRef = useRef<string | null>(null);
  const isPhone = useIsPhone();
  const phoneRef = useRef(isPhone);
  phoneRef.current = isPhone;
  const screenReader = useTerminalScreenReader();
  const screenReaderRef = useRef(screenReader);
  screenReaderRef.current = screenReader;

  const { t } = useTranslation(["thread", "common"]);
  const [status, setStatus] = useState<TerminalStatus>({ phase: "opening" });
  const [dimensions, setDimensions] = useState({ cols: 0, rows: 0 });
  const statusRef = useRef(status);
  statusRef.current = status;
  const [attempt, setAttempt] = useState(0);
  const [ctrlArmed, setCtrlArmed] = useState(false);
  const [selection, setSelection] = useState<TerminalSelection | null>(null);
  // xterm keeps Tab, so its input says which chord leads back to the panel's
  // controls; empty when that command is unbound.
  const hintId = useId();
  useKeybindingsVersion();
  const controlsHint = focusControlsHint();

  // Only retry startup when there is no known shell to attach to.
  // biome-ignore lint/correctness/useExhaustiveDependencies: attempt remounts the controller
  useEffect(() => {
    const element = surfaceRef.current;
    if (!element) return;
    const controller = new TerminalController();
    controllerRef.current = controller;
    controllerCallbackRef.current?.(controller);
    const reducedMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
    void controller.start({
      client,
      threadId,
      host,
      cwd: cwdRef.current,
      element,
      shell: shellRef.current,
      attachTo: attachTo ?? openedRef.current,
      inputDescribedBy: hintId,
      reducedMotion,
      screenReader: screenReaderRef.current,
      onStatus: setStatus,
      onShell: (spawned) => shellCallbackRef.current?.(spawned),
      onTitle: (title) => titleRef.current?.(title),
      onDimensions: (next) => {
        setDimensions(next);
        dimensionsRef.current?.(next);
      },
      onTerminal: (terminalId) => {
        openedRef.current = terminalId;
        terminalCallbackRef.current?.(terminalId);
      },
      onLink: (uri, event) => openTerminalLink(uri, threadId, event),
      // The phone has no editor to open a file in.
      ...(phoneRef.current
        ? {}
        : {
            fileLinks: (term) =>
              terminalFileLinks(term, { client, host, workspace: cwdRef.current }),
          }),
      ...(threadId ? { onSelection: setSelection } : {}),
      onFind: () => findRef.current?.(),
      onFindResults: (results) => findResultsRef.current?.(results),
      onCtrlUsed: () => setCtrlArmed(false),
    });
    return () => {
      setSelection(null);
      setCtrlArmed(false);
      controllerCallbackRef.current?.(null);
      controller.dispose();
      controllerRef.current = null;
    };
  }, [client, threadId, host, attachTo, attempt]);

  useEffect(() => {
    controllerRef.current?.setScreenReader(screenReader);
  }, [screenReader]);

  useEffect(() => {
    phaseRef.current?.(status.phase);
  }, [status.phase]);

  useEffect(() => {
    if (!active) return;
    const frame = window.requestAnimationFrame(() => controllerRef.current?.fit());
    return () => window.cancelAnimationFrame(frame);
  }, [active]);

  useEffect(() => {
    const off = client.onStatus((snapshot) => {
      if (snapshot.status === "online" && statusRef.current.phase === "offline") {
        setAttempt((value) => value + 1);
      }
    });
    return off;
  }, [client]);

  const sendKey = useCallback((sequence: string) => {
    controllerRef.current?.clipboard.withdraw();
    controllerRef.current?.send(sequence);
  }, []);

  const armCtrl = (armed: boolean) => {
    setCtrlArmed(armed);
    controllerRef.current?.armCtrl(armed);
  };

  const arrow = (direction: "A" | "B" | "C" | "D") => {
    controllerRef.current?.clipboard.withdraw();
    controllerRef.current?.sendArrow(direction, ctrlArmed);
    if (ctrlArmed) armCtrl(false);
  };

  // Cancel on the commit that hides or replaces the view. The old
  // controller's passive cleanup can be later than a clipboard promise.
  // biome-ignore lint/correctness/useExhaustiveDependencies: mirror the controller lifetime above
  useLayoutEffect(() => {
    if (!active) return;
    return () => controllerRef.current?.clipboard.cancel();
  }, [active, client, threadId, host, attachTo, attempt]);

  const paste = () => {
    if (active && viewRef.current) controllerRef.current?.clipboard.start(viewRef.current);
  };

  const addToChat = () => {
    if (!selection || !threadId) return;
    appendToComposer(threadId, terminalBlock(name || t("terminal.title"), selection.text));
    controllerRef.current?.clearSelection();
    setSelection(null);
  };

  const showOpening = status.phase === "opening";
  const showError = status.phase === "error";
  const showOffline = status.phase === "offline";
  const showReconnecting = status.phase === "reconnecting";
  const showClosed = status.phase === "closed";

  return (
    <div ref={viewRef} className="flex min-h-0 flex-1 flex-col">
      <div className="relative min-h-0 flex-1">
        <div
          ref={surfaceRef}
          className="terminal-surface absolute inset-0"
          role="application"
          aria-label={t("terminal.session")}
        />
        <span id={hintId} className="sr-only">
          {controlsHint.text}
        </span>

        {showOpening ? <TerminalOpening /> : null}

        {selection && active ? (
          <button
            type="button"
            className="q-cite"
            style={selectionActionAt(selection)}
            // Keep the selection: a press would otherwise move focus and end it.
            onMouseDown={(event) => event.preventDefault()}
            onClick={addToChat}
          >
            <MessageSquarePlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("terminal.addToChat")}
          </button>
        ) : null}

        {showOffline ? (
          <TerminalOffline
            hint={status.hint}
            onReconnect={() => {
              client.reconnectNow();
              setAttempt((value) => value + 1);
            }}
          />
        ) : showError ? (
          <TerminalNotice
            icon={<CircleAlertIcon className="size-5 text-[var(--danger)]" aria-hidden />}
            title={status.message}
            hint={status.hint ?? t("terminal.closeHint")}
            action={t("common:tryAgain")}
            onAction={() => {
              if (controllerRef.current?.retryAttach()) return;
              setAttempt((value) => value + 1);
            }}
          />
        ) : null}
      </div>

      {status.phase === "attached" ? (
        <div className="q-term-note">
          <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>{t("terminal.sized", { cols: dimensions.cols || "—" })}</span>
        </div>
      ) : null}

      <Toolbar
        className={cn("q-keybar sm:hidden", status.phase !== "attached" && "opacity-60")}
        aria-label={t("terminal.keys")}
        // A tap on a key must not take focus from xterm, or the on-screen
        // keyboard closes between Ctrl and the letter.
        onMouseDown={(event) => event.preventDefault()}
      >
        <KeyButton label={KEYCAP.esc} onPress={() => sendKey("\u001b")} />
        <KeyButton label={KEYCAP.tab} onPress={() => sendKey("\t")} />
        <Toggle
          aria-label={KEYCAP.ctrl}
          className={cn("q-key", ctrlArmed && "on")}
          pressed={ctrlArmed}
          onPressedChange={armCtrl}
        >
          {KEYCAP.ctrl}
        </Toggle>
        <KeyButton
          icon={<ArrowUpIcon strokeWidth={1.75} aria-hidden />}
          label="↑"
          ariaLabel={t("terminal.up")}
          onPress={() => arrow("A")}
        />
        <KeyButton
          icon={<ArrowDownIcon strokeWidth={1.75} aria-hidden />}
          label="↓"
          ariaLabel={t("terminal.down")}
          onPress={() => arrow("B")}
        />
        <KeyButton
          icon={<ArrowLeftIcon strokeWidth={1.75} aria-hidden />}
          label="←"
          ariaLabel={t("terminal.left")}
          onPress={() => arrow("D")}
        />
        <KeyButton
          icon={<ArrowRightIcon strokeWidth={1.75} aria-hidden />}
          label="→"
          ariaLabel={t("terminal.right")}
          onPress={() => arrow("C")}
        />
        <KeyButton label={t("terminal.paste")} onPress={paste} />
      </Toolbar>

      {showReconnecting || showClosed ? (
        // Quiet: the screen stays readable; a reconnect attaches on its own,
        // and a closed terminal is never replaced by a new shell.
        <div
          role="status"
          className="flex min-h-8 shrink-0 items-center justify-center gap-1.5 border-t border-[var(--line)] bg-[var(--bg-sunk)] px-3 py-1.5 text-center text-xs text-[var(--fg-3)]"
        >
          {showReconnecting ? (
            <WifiOffIcon className="size-3.5 shrink-0" strokeWidth={1.75} aria-hidden />
          ) : null}
          <span>
            {showReconnecting
              ? (status.message ?? t("terminal.reconnecting"))
              : `${status.message ?? t("terminal.closedAway")} ${status.hint ?? t("terminal.closeHint")}`}
          </span>
        </div>
      ) : null}

      {status.phase === "exited" ? (
        <div className="flex h-8 shrink-0 items-center justify-center border-t border-[var(--line)] bg-[var(--bg-sunk)] text-xs text-[var(--fg-3)]">
          {status.exit
            ? status.exit.signal
              ? t("terminal.exitedSignal", { signal: status.exit.signal })
              : t("terminal.exitedStatus", { status: status.exit.status })
            : t("terminal.exited")}
        </div>
      ) : null}
    </div>
  );
}

/** Just under the selection's end, kept on screen. */
function selectionActionAt(selection: TerminalSelection): { top: number; left: number } {
  const width = 130;
  const height = 28;
  const left = Math.max(8, Math.min(selection.left - width / 2, window.innerWidth - width - 8));
  const top = Math.min(selection.bottom + 6, window.innerHeight - height - 8);
  return { top, left };
}

function TerminalNotice({
  icon,
  title,
  hint,
  action,
  onAction,
}: {
  icon: ReactNode;
  title: ReactNode;
  hint: ReactNode;
  action: string;
  onAction: () => void;
}) {
  return (
    <div
      className="absolute inset-0 flex flex-col items-center justify-center gap-2 px-6 text-center"
      style={{ background: "var(--bg-sunk)", color: "var(--fg)" }}
    >
      {icon}
      <p className="text-sm font-medium text-[var(--fg)]">{title}</p>
      <p className="max-w-[46ch] text-xs text-[var(--fg-2)]">{hint}</p>
      <button
        type="button"
        className="mt-1 inline-flex h-7 items-center gap-1.5 rounded-lg border border-[var(--line-2)] px-2.5 text-xs font-medium text-[var(--fg)] transition-colors hover:bg-[var(--hover)]"
        onClick={onAction}
      >
        <RefreshCwIcon className="size-3" aria-hidden />
        {action}
      </button>
    </div>
  );
}

/** The daemon cannot be reached; the terminal opens when it is back. */
export function TerminalOffline({
  hint,
  onReconnect,
}: {
  hint?: string | undefined;
  onReconnect: () => void;
}) {
  const { t } = useTranslation("thread");
  return (
    <TerminalNotice
      icon={<WifiOffIcon className="size-5 text-[var(--fg-3)]" aria-hidden />}
      title={t("terminal.daemonOffline")}
      hint={hint ?? t("terminal.reconnectHint")}
      action={t("terminal.reconnect")}
      onAction={onReconnect}
    />
  );
}

/** The shell's first prompt line, where xterm will draw it. */
export function TerminalOpening() {
  const { t } = useTranslation("thread");
  return (
    <LoadingState
      label={t("terminal.opening")}
      className="pointer-events-none absolute inset-0"
      bodyClassName="flex items-center gap-2 px-2 py-1.5"
    >
      <Skeleton width={148} height={9} />
      <Skeleton shape="block" width={7} height={14} />
    </LoadingState>
  );
}

function KeyButton({
  label,
  ariaLabel,
  icon,
  onPress,
}: {
  label: string;
  ariaLabel?: string;
  icon?: ReactNode;
  onPress: () => void;
}) {
  return (
    <ToolbarButton aria-label={ariaLabel ?? label} className="q-key" onClick={onPress}>
      {icon ?? label}
    </ToolbarButton>
  );
}
