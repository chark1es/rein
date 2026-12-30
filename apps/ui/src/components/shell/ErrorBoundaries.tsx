import { CircleAlertIcon, CopyIcon, RefreshCwIcon, RotateCcwIcon } from "lucide-react";
import { Component, type ErrorInfo, type ReactNode, useEffect, useState } from "react";

import { SwapLabel } from "@/components/common/SwapLabel";
import { i18n } from "@/lib/i18n";
import { noteRenderCrash } from "@/lib/renderHealth";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";

/*
 * Containment for render errors outside the thread pane (which has its own
 * `ThreadErrorBoundary`). Without these, one undefined read in the sidebar, a
 * panel or a dialog unmounts the whole app: a blank window (black on a dark
 * phone) with no way back. The fallbacks are plain markup read through the
 * module-level `i18n`, with no store hooks or providers, so they cannot fail
 * the way the screen they replace did. Every caught error is logged and
 * reported to `renderHealth`, so a test or the phone's OTA check still sees it.
 */

/** What a bug report needs: the error and where it happened, nothing personal. */
export function errorDetails(error: Error, where: string, componentStack?: string | null): string {
  return [
    `where: ${where}`,
    `error: ${error.name}: ${error.message}`,
    `page: ${typeof location === "undefined" ? "" : location.pathname}`,
    `agent: ${typeof navigator === "undefined" ? "" : navigator.userAgent}`,
    `time: ${new Date().toISOString()}`,
    error.stack ?? "",
    componentStack ? `component stack:${componentStack}` : "",
  ]
    .filter(Boolean)
    .join("\n")
    .trim();
}

/**
 * Copy details, confirmed in place: the app fallback has no toaster (it
 * replaced the shell that held it), and a webview may have no clipboard. When
 * copying is not possible the details appear as selectable text instead.
 */
export function CopyDetailsButton({ details }: { details: () => string }) {
  const [state, setState] = useState<"idle" | "copied" | "manual">("idle");
  const [text, setText] = useState("");
  useEffect(() => {
    if (state !== "copied") return;
    const timer = window.setTimeout(() => setState("idle"), 2_000);
    return () => window.clearTimeout(timer);
  }, [state]);
  const copy = () => {
    const value = details();
    setText(value);
    const clipboard = typeof navigator === "undefined" ? undefined : navigator.clipboard;
    if (!clipboard?.writeText) {
      setState("manual");
      return;
    }
    clipboard.writeText(value).then(
      () => setState("copied"),
      () => setState("manual"),
    );
  };
  return (
    <>
      <button type="button" className="q-btn ghost" onClick={copy} aria-live="polite">
        <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        <SwapLabel
          labels={[i18n.t("common:crash.copyDetails"), i18n.t("common:crash.copied")]}
          on={state === "copied"}
        />
      </button>
      {state === "manual" ? (
        <div className="w-full basis-full text-start" data-crash-details>
          <p className="m-0 q-faint" style={{ fontSize: 12 }}>
            {i18n.t("common:crash.copyManual")}
          </p>
          <pre
            className="q-mono q-scroll"
            style={{
              maxHeight: 160,
              overflow: "auto",
              userSelect: "text",
              whiteSpace: "pre-wrap",
              fontSize: 11,
              margin: "4px 0 0",
            }}
          >
            {text}
          </pre>
        </div>
      ) : null}
    </>
  );
}

function asError(error: unknown): Error {
  return error instanceof Error ? error : new Error(String(error));
}

/** Reloads the page; replaced in tests. */
export const appReload = { run: () => window.location.reload() };

type AppState = { error: Error | null; stack: string | null };

/**
 * The last line of defence around the whole shell: a failure no region caught
 * shows Try again, Reload and Copy details instead of a blank window.
 */
export class AppErrorBoundary extends Component<{ children: ReactNode }, AppState> {
  override state: AppState = { error: null, stack: null };

  static getDerivedStateFromError(error: unknown): Partial<AppState> {
    return { error: asError(error) };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    noteRenderCrash();
    this.setState({ stack: info.componentStack ?? null });
    // i18n-ignore-next-line: a developer log, not shown to the person
    console.error("rein failed to draw", error, info.componentStack);
  }

  private readonly retry = () => this.setState({ error: null, stack: null });

  override render(): ReactNode {
    const { error, stack } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="q-app q-app-failed" style={{ height: "100%" }}>
        <div className="q-center-empty">
          <div className="q-empty w-fit max-w-115" style={{ padding: 0 }} role="alert">
            <span className="q-danger">
              <CircleAlertIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
            </span>
            <h3 style={{ fontSize: 16, lineHeight: "24px", marginTop: 10 }}>
              {i18n.t("common:crash.appTitle")}
            </h3>
            <p className="m-0">{i18n.t("common:crash.appBody")}</p>
            <div className="flex flex-wrap justify-center gap-2">
              <button type="button" className="q-btn primary" onClick={this.retry}>
                <RotateCcwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {i18n.t("common:crash.tryAgain")}
              </button>
              <button type="button" className="q-btn secondary" onClick={() => appReload.run()}>
                <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {i18n.t("common:crash.reload")}
              </button>
              <CopyDetailsButton details={() => errorDetails(error, "app", stack)} />
            </div>
          </div>
        </div>
      </div>
    );
  }
}

/** How long one region's "failed and was closed" toast stays quiet after showing. */
export const HIDDEN_TOAST_QUIET_MS = 60_000;
const hiddenToastAt = new Map<string, number>();

/**
 * Whether a hidden region's failure should say so now. A banner that fails
 * on every route change would otherwise toast on every click; it says so once
 * a minute at most.
 */
function shouldToastHidden(region: string): boolean {
  const now = Date.now();
  const last = hiddenToastAt.get(region);
  if (last !== undefined && now - last < HIDDEN_TOAST_QUIET_MS) return false;
  hiddenToastAt.set(region, now);
  return true;
}

export function resetHiddenToastsForTests(): void {
  hiddenToastAt.clear();
}

type RegionProps = {
  /** A name for the logs and the copied details, such as `sidebar`. */
  region: string;
  /** Changing this clears a caught error: another thread, route or screen. */
  resetKey?: unknown;
  /**
   * `panel` (the default) fills the region's place with a quiet note and Try
   * again; `hidden` draws nothing and says so in a toast, for overlays,
   * banners and dialogs, which have no place of their own to fill.
   */
  fallback?: "panel" | "hidden";
  /** Classes for the fallback's container, so it takes the region's space. */
  className?: string;
  /** Called once a render error is caught, e.g. to close the sheet that failed. */
  onFail?: () => void;
  /** Leaves the screen that failed, for a region with nothing else to leave it by. */
  onBack?: (() => void) | undefined;
  children: ReactNode;
};
type RegionState = { error: Error | null; stack: string | null; resetKey: unknown };

/**
 * Keeps a render error inside one region of the shell, so a broken sidebar
 * or panel leaves the conversation usable.
 */
export class RegionBoundary extends Component<RegionProps, RegionState> {
  override state: RegionState = { error: null, stack: null, resetKey: this.props.resetKey };

  static getDerivedStateFromError(error: unknown): Partial<RegionState> {
    return { error: asError(error) };
  }

  static getDerivedStateFromProps(
    props: RegionProps,
    state: RegionState,
  ): Partial<RegionState> | null {
    return Object.is(props.resetKey, state.resetKey)
      ? null
      : { error: null, stack: null, resetKey: props.resetKey };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    noteRenderCrash();
    this.setState({ stack: info.componentStack ?? null });
    // i18n-ignore-next-line: a developer log, not shown to the person
    console.error(`The ${this.props.region} region failed to draw`, error, info.componentStack);
    if (this.props.fallback === "hidden" && shouldToastHidden(this.props.region)) {
      pushToast({ title: i18n.t("common:crash.hidden"), variant: "error" });
    }
    this.props.onFail?.();
  }

  private readonly retry = () => this.setState({ error: null, stack: null });

  override render(): ReactNode {
    const { error, stack } = this.state;
    if (!error) return this.props.children;
    if (this.props.fallback === "hidden") return null;
    return (
      <div
        className={cn("flex h-full min-h-0 min-w-0 flex-1 flex-col", this.props.className)}
        data-region-failed={this.props.region}
      >
        <div className="q-center-empty">
          <div className="q-empty w-fit max-w-115" style={{ padding: 0 }} role="alert">
            <span className="q-faint">
              <CircleAlertIcon className="q-icon s18" strokeWidth={1.5} aria-hidden />
            </span>
            <h3 style={{ fontSize: 14, lineHeight: "20px", marginTop: 6 }}>
              {i18n.t("common:crash.regionTitle")}
            </h3>
            <p className="m-0">{i18n.t("common:crash.regionBody")}</p>
            <div className="flex flex-wrap justify-center gap-2">
              {this.props.onBack ? (
                <button type="button" className="q-btn secondary" onClick={this.props.onBack}>
                  {i18n.t("common:back")}
                </button>
              ) : null}
              <button type="button" className="q-btn secondary" onClick={this.retry}>
                <RotateCcwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {i18n.t("common:crash.tryAgain")}
              </button>
              <CopyDetailsButton details={() => errorDetails(error, this.props.region, stack)} />
            </div>
          </div>
        </div>
      </div>
    );
  }
}
