import { ChevronLeftIcon, CircleAlertIcon, CopyIcon, RefreshCwIcon } from "lucide-react";
import { Component, type ErrorInfo, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
import { useIsPhone } from "@/hooks/use-media-query";
import { goUp } from "@/lib/platform/goBack";
import { noteRenderCrash } from "@/lib/renderHealth";
import { retryThread, useApp } from "@/lib/store/appStore";

/**
 * What the thread screen shows when it failed to draw: its header (where the
 * person is, and the way back) and what happened, with a retry. Built from
 * the plainest pieces so that it does not fail the same way.
 */
export function ThreadDrawFailed({
  threadId,
  error,
  onRetry,
}: {
  threadId: string;
  error: Error;
  onRetry: () => void;
}) {
  const { t } = useTranslation(["thread", "common"]);
  const isPhone = useIsPhone();
  const title = useApp((state) => state.threads[threadId]?.title) ?? t("header.thread");
  const back = () => goUp({ kind: "inbox" });
  return (
    <main className="q-main" aria-label={title}>
      {isPhone ? (
        <>
          <div className="q-ph-nav">
            <button type="button" className="navbtn" aria-label={t("header.back")} onClick={back}>
              <ChevronLeftIcon className="q-icon s22 -ms-1" strokeWidth={1.5} aria-hidden />
              {t("header.inbox")}
            </button>
            <span className="ttl" />
          </div>
          <div className="q-ph-th-title">
            <div className="q-ph-th-name" title={title}>
              {title}
            </div>
          </div>
        </>
      ) : (
        <header className="q-th-head">
          <div className="q-th-titles">
            <div className="q-th-crumb">
              <h1 className="q-th-name">{title}</h1>
            </div>
          </div>
        </header>
      )}
      <div className="q-center-empty">
        <div className="q-empty w-fit max-w-115" style={{ padding: 0 }} role="alert">
          <span className="q-danger">
            <CircleAlertIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
          </span>
          <h3 style={{ fontSize: 16, lineHeight: "24px", marginTop: 10 }}>
            {t("pane.drawFailed")}
          </h3>
          <p className="m-0">{t("pane.drawFailedBody")}</p>
          <div className="flex gap-2">
            <button type="button" className="q-btn primary" onClick={onRetry}>
              <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("common:retry")}
            </button>
            {isPhone ? null : (
              <button type="button" className="q-btn secondary" onClick={back}>
                {t("header.back")}
              </button>
            )}
          </div>
          {/* The raw failure is for a bug report, not the person: behind the
              same disclosure as a thread that failed to load. */}
          <Collapsible className="self-stretch text-xs text-muted-foreground">
            <CollapsibleTrigger className="text-xs">{t("pane.details")}</CollapsibleTrigger>
            <CollapsiblePanel>
              <dl className="q-kv" style={{ marginTop: 10, textAlign: "left" }}>
                <dt>{t("pane.thread")}</dt>
                <dd className="q-num">{threadId}</dd>
                <dt>{t("pane.error")}</dt>
                <dd>{error.message}</dd>
              </dl>
              <button
                type="button"
                className="q-btn ghost"
                style={{ marginTop: 8, marginLeft: -10 }}
                onClick={() => {
                  void navigator.clipboard?.writeText(
                    [`thread: ${threadId}`, `error: ${error.message}`, error.stack ?? ""]
                      .join("\n")
                      .trim(),
                  );
                }}
              >
                <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("pane.copyDiagnostics")}
              </button>
            </CollapsiblePanel>
          </Collapsible>
        </div>
      </div>
    </main>
  );
}

type Props = { threadId: string; children: ReactNode };
type State = { error: Error | null; threadId: string };

/**
 * Keeps a failure to draw one thread inside the thread screen. Without it,
 * React unmounts the whole app and the window is left as its bare background:
 * a black screen on a dark phone, with no way back. Opening another thread,
 * or Retry, draws the screen again; Retry also reads the thread again.
 */
export class ThreadErrorBoundary extends Component<Props, State> {
  override state: State = { error: null, threadId: this.props.threadId };

  static getDerivedStateFromError(error: unknown): Partial<State> {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  static getDerivedStateFromProps(props: Props, state: State): Partial<State> | null {
    // Another thread starts with a clean screen.
    return props.threadId === state.threadId ? null : { error: null, threadId: props.threadId };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    // A thread that fails to draw is a broken interface too: the phone must
    // not confirm a downloaded bundle that shows this screen (ADR-120/222).
    noteRenderCrash();
    // i18n-ignore-next-line: a developer log, not shown to the person
    console.error("The thread screen failed to draw", error, info.componentStack);
  }

  private readonly retry = () => {
    retryThread(this.props.threadId);
    this.setState({ error: null });
  };

  override render(): ReactNode {
    const { error } = this.state;
    if (error) {
      return <ThreadDrawFailed threadId={this.props.threadId} error={error} onRetry={this.retry} />;
    }
    return this.props.children;
  }
}
