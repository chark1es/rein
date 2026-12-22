import { CheckIcon, RefreshCwIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/utils";
import "./RefreshButton.css";

type Phase = "idle" | "busy" | "done";

/** A refresh that answers too fast to see still spins for this long. */
const MIN_SPIN_MS = 450;
/** How long "Refreshed" stays before the button returns to rest. */
const DONE_MS = 1_600;

function clearTimer(timer: { current: number | null }) {
  if (timer.current !== null) window.clearTimeout(timer.current);
  timer.current = null;
}

/**
 * A Refresh button that shows what it is doing.
 *
 * While the work runs the icon spins and the label reads "Refreshing…"; when
 * it succeeds a check and "Refreshed" stay for a moment. Every label is laid
 * out in the same grid cell, so the button keeps the width of the longest one
 * and the row beside it never shifts. It is always borderless and its label
 * sits at the trailing edge, so the reserved width never shows; put it first
 * in a group of actions, where that width falls outside the group.
 *
 * Success has to be reported: `onRefresh` returns `false` (or throws) when the
 * data was not refreshed, and a caller that only starts work passes `busy`
 * and `failed` from its own state. A failure returns the button to rest; the
 * caller shows its error where the data lives.
 */
export function RefreshButton({
  onRefresh,
  label,
  disabled = false,
  busy = false,
  failed = false,
  className,
}: {
  /** Resolve `false` (or throw) when the refresh did not succeed. */
  onRefresh: () => unknown;
  /** The resting label; defaults to "Refresh". */
  label?: string;
  disabled?: boolean;
  /**
   * The caller's own loading flag, for a refresh that only starts work (bumps
   * a key, kicks an effect). The button keeps spinning until it clears.
   */
  busy?: boolean;
  /** The caller's own error flag, read once `busy` clears. */
  failed?: boolean;
  className?: string;
}) {
  const { t } = useTranslation("common");
  const [phase, setPhase] = useState<Phase>("idle");
  // The attempt whose `onRefresh` has returned, waiting for `busy` to clear.
  const [settled, setSettled] = useState<{ attempt: number; ok: boolean } | null>(null);
  const attempt = useRef(0);
  const running = useRef(false);
  const mounted = useRef(true);
  const timer = useRef<number | null>(null);
  // The minimum-spin wait; cleared on unmount with the "Refreshed" timer.
  const spin = useRef<number | null>(null);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      clearTimer(timer);
      clearTimer(spin);
    };
  }, []);

  const run = async () => {
    // One attempt at a time: a click while one is in flight does nothing.
    if (running.current) return;
    running.current = true;
    clearTimer(timer);
    attempt.current += 1;
    const current = attempt.current;
    setPhase("busy");
    const started = Date.now();
    let ok: boolean;
    try {
      ok = (await onRefresh()) !== false;
    } catch {
      ok = false;
    }
    const wait = MIN_SPIN_MS - (Date.now() - started);
    if (wait > 0) {
      await new Promise<void>((resolve) => {
        spin.current = window.setTimeout(() => {
          spin.current = null;
          resolve();
        }, wait);
      });
    }
    if (!mounted.current) return;
    setSettled({ attempt: current, ok });
  };

  useEffect(() => {
    if (!settled || busy || settled.attempt !== attempt.current) return;
    setSettled(null);
    running.current = false;
    clearTimer(timer);
    if (!settled.ok || failed) {
      setPhase("idle");
      return;
    }
    setPhase("done");
    timer.current = window.setTimeout(() => {
      timer.current = null;
      if (mounted.current) setPhase("idle");
    }, DONE_MS);
  }, [settled, busy, failed]);

  const rest = label ?? t("refresh");
  return (
    <>
      <button
        type="button"
        className={cn("q-btn ghost q-refresh", className)}
        disabled={disabled && phase !== "busy"}
        aria-busy={phase === "busy" || undefined}
        data-phase={phase}
        onClick={() => void run()}
      >
        <span className="q-swap">
          <span className="q-swap-i" data-on={phase === "idle" || undefined}>
            <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {rest}
          </span>
          <span className="q-swap-i" data-on={phase === "busy" || undefined}>
            <RefreshCwIcon
              className={cn("q-icon s14", phase === "busy" && "q-spin")}
              strokeWidth={1.5}
              aria-hidden
            />
            {t("refreshing")}
          </span>
          <span className="q-swap-i" data-on={phase === "done" || undefined}>
            <CheckIcon className="q-icon s14" strokeWidth={2} aria-hidden />
            {t("refreshed")}
          </span>
        </span>
      </button>
      <span className="sr-only" role="status">
        {phase === "done" ? t("refreshed") : ""}
      </span>
    </>
  );
}
