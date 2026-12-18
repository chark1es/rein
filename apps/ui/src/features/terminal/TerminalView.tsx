import { Toggle } from "@ui-sdk/react/toggle";
import { Toolbar, ToolbarButton } from "@ui-sdk/react/toolbar";
import {
  ArrowDownIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  ArrowUpIcon,
  CircleAlertIcon,
  RefreshCwIcon,
  WifiOffIcon,
} from "lucide-react";
import { type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import type { ReinClient } from "@/lib/client/client";
import { useKeybindingsVersion } from "@/lib/keybindings";
import { cn } from "@/lib/utils";
import { focusControlsHint } from "./focus-controls";

import {
  TerminalController,
  type TerminalPhase,
  type TerminalShellChoice,
  type TerminalStatus,
} from "./terminal-controller";

const CTRL_ARROWS: Record<string, string> = {
  ArrowUp: "\u001b[1;5A",
  ArrowDown: "\u001b[1;5B",
  ArrowRight: "\u001b[1;5C",
  ArrowLeft: "\u001b[1;5D",
};

const ARROWS: Record<string, string> = {
  ArrowUp: "\u001b[A",
  ArrowDown: "\u001b[B",
  ArrowRight: "\u001b[C",
  ArrowLeft: "\u001b[D",
};

/** Keycaps read the same in every language (docs/i18n.md). */
const KEYCAP = { esc: "Esc", tab: "Tab", ctrl: "Ctrl" } as const;

export function TerminalView({
  client,
  threadId,
  host,
  cwd,
  shell = null,
  attachTo = null,
  active,
  onShell,
  onPhase,
  onTitle,
  onController,
  onDimensions,
}: {
  client: ReinClient;
  threadId: string | null;
  host: string;
  cwd: string;
  /** Shell this session opens with; read when it (re)starts, never remounts it. */
  shell?: TerminalShellChoice | null;
  /** An existing terminal to attach to instead of opening one (ADR-147). */
  attachTo?: string | null;
  active: boolean;
  /** The executable the daemon spawned. */
  onShell?: (shell: string) => void;
  /** The session's phase each time it changes (opening, attached, error…). */
  onPhase?: (phase: TerminalPhase) => void;
  /** A title the program set (OSC 0/2). */
  onTitle?: (title: string) => void;
  onController?: (controller: TerminalController | null) => void;
  onDimensions?: (dimensions: { cols: number; rows: number }) => void;
}) {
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

  const { t } = useTranslation(["thread", "common"]);
  const [status, setStatus] = useState<TerminalStatus>({ phase: "opening" });
  const [dimensions, setDimensions] = useState({ cols: 0, rows: 0 });
  const statusRef = useRef(status);
  statusRef.current = status;
  const [attempt, setAttempt] = useState(0);
  const [ctrlArmed, setCtrlArmed] = useState(false);
  // xterm keeps Tab, so its input says which chord leads back to the panel's
  // controls; empty when that command is unbound.
  const hintId = useId();
  useKeybindingsVersion();
  const controlsHint = focusControlsHint();

  // `attempt` is a retry counter: bumping it tears the controller down and
  // starts a fresh xterm/session, which is the only reason it is a dependency.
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
      cwd,
      element,
      shell: shellRef.current,
      attachTo,
      inputDescribedBy: hintId,
      reducedMotion,
      onStatus: setStatus,
      onShell: (spawned) => shellCallbackRef.current?.(spawned),
      onTitle: (title) => titleRef.current?.(title),
      onDimensions: (next) => {
        setDimensions(next);
        dimensionsRef.current?.(next);
      },
    });
    return () => {
      controllerCallbackRef.current?.(null);
      controller.dispose();
      controllerRef.current = null;
    };
  }, [client, threadId, host, cwd, attachTo, attempt]);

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
    controllerRef.current?.send(sequence);
  }, []);

  const arrow = (key: string) => {
    const sequence = ctrlArmed ? CTRL_ARROWS[key] : ARROWS[key];
    if (!sequence) return;
    sendKey(sequence);
    if (ctrlArmed) setCtrlArmed(false);
  };

  const paste = async () => {
    try {
      const text = await navigator.clipboard?.readText();
      // Through xterm, so a program in bracketed-paste mode gets the markers.
      if (text) controllerRef.current?.paste(text);
    } catch {
      // Clipboard access can be denied on a non-secure origin; the user can
      // still paste straight into xterm on desktop.
    }
  };

  const showOpening = status.phase === "opening";
  const showError = status.phase === "error";
  const showOffline = status.phase === "offline";
  const showReconnecting = status.phase === "reconnecting";
  const showClosed = status.phase === "closed";

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="relative min-h-0 flex-1">
        <div
          ref={surfaceRef}
          className={cn(
            "terminal-surface absolute inset-0 motion-safe:transition-opacity",
            // Read-only until it is live again.
            (showReconnecting || showClosed) && "opacity-60",
          )}
          role="application"
          aria-label={t("terminal.session")}
        />
        <span id={hintId} className="sr-only">
          {controlsHint.text}
        </span>

        {showOpening ? (
          // The shell's first prompt line, where xterm will draw it.
          <LoadingState
            label={t("terminal.opening")}
            className="pointer-events-none absolute inset-0"
            bodyClassName="flex items-center gap-2 px-2 py-1.5"
          >
            <Skeleton width={148} height={9} />
            <Skeleton shape="block" width={7} height={14} />
          </LoadingState>
        ) : null}

        {showError || showOffline ? (
          <div
            className="absolute inset-0 flex flex-col items-center justify-center gap-2 px-6 text-center"
            style={{ background: "var(--bg-sunk)", color: "var(--fg)" }}
          >
            {showOffline ? (
              <WifiOffIcon className="size-5 text-[var(--fg-3)]" aria-hidden />
            ) : (
              <CircleAlertIcon className="size-5 text-[var(--danger)]" aria-hidden />
            )}
            <p className="text-sm font-medium text-[var(--fg)]">
              {showOffline ? t("terminal.daemonOffline") : status.message}
            </p>
            <p className="max-w-[46ch] text-xs text-[var(--fg-2)]">
              {status.hint ?? (showOffline ? t("terminal.reconnectHint") : t("terminal.closeHint"))}
            </p>
            <button
              type="button"
              className="mt-1 inline-flex h-7 items-center gap-1.5 rounded-lg border border-[var(--line-2)] px-2.5 text-xs font-medium text-[var(--fg)] transition-colors hover:bg-[var(--hover)]"
              onClick={() => {
                if (showOffline) client.reconnectNow();
                setAttempt((value) => value + 1);
              }}
            >
              <RefreshCwIcon className="size-3" aria-hidden />
              {showOffline ? t("terminal.reconnect") : t("common:tryAgain")}
            </button>
          </div>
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
      >
        <KeyButton label={KEYCAP.esc} onPress={() => sendKey("\u001b")} />
        <KeyButton label={KEYCAP.tab} onPress={() => sendKey("\t")} />
        <Toggle
          aria-label={KEYCAP.ctrl}
          className={cn("q-key", ctrlArmed && "on")}
          pressed={ctrlArmed}
          onPressedChange={setCtrlArmed}
        >
          {KEYCAP.ctrl}
        </Toggle>
        <KeyButton
          icon={<ArrowUpIcon strokeWidth={1.75} aria-hidden />}
          label="↑"
          ariaLabel={t("terminal.up")}
          onPress={() => arrow("ArrowUp")}
        />
        <KeyButton
          icon={<ArrowDownIcon strokeWidth={1.75} aria-hidden />}
          label="↓"
          ariaLabel={t("terminal.down")}
          onPress={() => arrow("ArrowDown")}
        />
        <KeyButton
          icon={<ArrowLeftIcon strokeWidth={1.75} aria-hidden />}
          label="←"
          ariaLabel={t("terminal.left")}
          onPress={() => arrow("ArrowLeft")}
        />
        <KeyButton
          icon={<ArrowRightIcon strokeWidth={1.75} aria-hidden />}
          label="→"
          ariaLabel={t("terminal.right")}
          onPress={() => arrow("ArrowRight")}
        />
        <KeyButton label={t("terminal.paste")} onPress={() => void paste()} />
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
