import { CircleAlertIcon, RefreshCwIcon } from "lucide-react";
import {
  Component,
  type ComponentProps,
  type ComponentType,
  type ErrorInfo,
  type LazyExoticComponent,
  lazy,
  type ReactNode,
  Suspense,
} from "react";
import { useTranslation } from "react-i18next";

import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { LoadingState, Skeleton, SkeletonText } from "@/components/ui/skeleton";
import { closeReview, useProjectConfigState } from "@/features/projectConfig/store";
import { closeSideChatAsk, useSideChatAsk } from "@/features/sideChats/sideChatStore";
import { closeMoveThread, useMovingThread } from "@/features/threads/extras";
import { cn } from "@/lib/utils";

/*
 * Screens that pull in a large library load the first time they open, not at
 * startup (ADR-114): the editor (CodeMirror), the terminal (xterm and its
 * WebGL renderer) and Usage. Startup matters most in the phone's WebView,
 * where none of the three is usually opened.
 *
 * Loading on first use brings a failure startup never had: the code may not
 * arrive. A window kept open across a deploy asks for chunk names the new
 * build dropped, and an offline one gets nothing. `staleChunks.ts` reloads the
 * page once for the first case; whatever is left lands here, on the one
 * screen that failed, with Retry, instead of unmounting the app.
 *
 * Rarely opened screens without a large library load the same way, to keep
 * the startup bundle in its budget: Settings (every page, Hosts & devices
 * included), the Move to project and side question dialogs, and with them
 * the rein.json review, the project actions menu's rows and what rein says
 * about a run (ADR-147). Those ride in the thread extras chunk, which already
 * holds what they use, so they add no chunk of their own.
 */

/** A screen's code could not be fetched. */
export class PaneLoadError extends Error {
  constructor(cause: unknown) {
    // i18n-ignore-next-line: a developer-facing error, shown only in Details
    super(cause instanceof Error ? cause.message : "The screen's code did not load", { cause });
    this.name = "PaneLoadError";
  }
}

/**
 * A lazily loaded screen that can be imported again. React keeps a rejected
 * lazy import for good, so a retry swaps in a fresh lazy component once the
 * import has succeeded.
 */
export type LazyPane<P> = {
  current: LazyExoticComponent<ComponentType<P>>;
  /** Imports again; resolves once the code is in, rejects if it is not. */
  retry: () => Promise<void>;
};

export function lazyPane<P>(load: () => Promise<ComponentType<P> | undefined>): LazyPane<P> {
  const imported = async () => {
    let loaded: ComponentType<P> | undefined;
    try {
      loaded = await load();
    } catch (error) {
      throw new PaneLoadError(error);
    }
    // Vite resolves a failed import to nothing once a reload is under way.
    if (!loaded) throw new PaneLoadError(undefined);
    return { default: loaded };
  };
  const pane: LazyPane<P> = {
    current: lazy(imported),
    retry: async () => {
      const ready = await imported();
      pane.current = lazy(async () => ready);
    },
  };
  return pane;
}

const ide = lazyPane(() => import("@/features/ide/IdePane").then((module) => module?.IdePane));
const usage = lazyPane(() =>
  import("@/features/usage/UsagePage").then((module) => module?.UsagePage),
);
const terminal = lazyPane(() =>
  import("@/features/terminal/TerminalPanel").then((module) => module?.TerminalPanel),
);
const settings = lazyPane<{ section?: string | undefined }>(() =>
  import("@/components/pages/SettingsPage").then((module) => module?.SettingsPage),
);
const threadExtras = lazyPane(() =>
  import("@/features/threads/ThreadExtrasDialogs").then((module) => module?.ThreadExtrasDialogs),
);

const projectConfigReview = lazyPane(() =>
  import("@/features/threads/ThreadExtrasDialogs").then(
    (module) => module?.ProjectConfigReviewDialog,
  ),
);

/** Reloads the page; replaced in tests. */
export const pageReload = { run: () => window.location.reload() };

type BoundaryProps = {
  /** What fills the screen's place when its code did not load. */
  failed: (retry: () => void, retrying: boolean) => ReactNode;
  children: (attempt: number) => ReactNode;
  retry: () => Promise<void>;
};
type BoundaryState = { error: Error | null; attempt: number; retrying: boolean };

/**
 * Catches a screen whose code did not load and offers Retry: import again,
 * and when that fails too, load the page again (a deploy renamed the code).
 * Any other failure is not this boundary's: it goes on to the one above, as
 * it did when these screens were in the startup bundle.
 */
export class PaneLoadBoundary extends Component<BoundaryProps, BoundaryState> {
  override state: BoundaryState = { error: null, attempt: 0, retrying: false };

  static getDerivedStateFromError(error: unknown): Partial<BoundaryState> {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    if (!(error instanceof PaneLoadError)) return;
    // i18n-ignore-next-line: a developer log, not shown to the person
    console.error("A screen's code did not load", error, info.componentStack);
  }

  private readonly retry = () => {
    if (this.state.retrying) return;
    this.setState({ retrying: true });
    this.props.retry().then(
      () =>
        this.setState((state) => ({ error: null, attempt: state.attempt + 1, retrying: false })),
      () => pageReload.run(),
    );
  };

  override render(): ReactNode {
    const { error, attempt, retrying } = this.state;
    if (error && !(error instanceof PaneLoadError)) throw error;
    if (error) return this.props.failed(this.retry, retrying);
    return this.props.children(attempt);
  }
}

/** What a screen shows when its code did not load. */
function LoadFailed({ retry, retrying }: { retry: () => void; retrying: boolean }) {
  const { t } = useTranslation("common");
  return (
    <div className="q-center-empty">
      <div className="q-empty w-fit max-w-115" style={{ padding: 0 }} role="alert">
        <span className="q-danger">
          <CircleAlertIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
        </span>
        <h3 style={{ fontSize: 16, lineHeight: "24px", marginTop: 10 }}>
          {t("paneLoadFailed.title")}
        </h3>
        <p className="m-0">{t("paneLoadFailed.body")}</p>
        <button type="button" className="q-btn primary" onClick={retry} disabled={retrying}>
          <RefreshCwIcon
            className={cn("q-icon s14", retrying && "q-spin")}
            strokeWidth={1.5}
            aria-hidden
          />
          {t("retry")}
        </button>
      </div>
    </div>
  );
}

/** Usage arriving: its title, a row of figures and a chart, as placeholders. */
function PageArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState label={t("loading")} className="q-page" bodyClassName="q-wrap">
      <div className="flex flex-col gap-4">
        <Skeleton width={120} height={16} />
        <div className="flex gap-3">
          {["a", "b", "c"].map((key) => (
            <Skeleton key={key} shape="block" height={64} style={{ flex: 1 }} />
          ))}
        </div>
        <Skeleton shape="block" width="100%" height={180} />
        <SkeletonText lines={3} />
      </div>
    </LoadingState>
  );
}

/** The editor arriving: a file list beside a few lines of code. */
function EditorArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState
      label={t("loading")}
      className="flex min-h-0 flex-1"
      bodyClassName="flex flex-1 gap-6 p-4"
    >
      <div className="flex w-52 flex-col gap-2.5">
        {["58%", "72%", "44%", "66%", "50%"].map((width) => (
          <Skeleton key={width} width={width} height={10} />
        ))}
      </div>
      <div className="flex flex-1 flex-col gap-2.5">
        {["38%", "62%", "54%", "70%", "46%", "58%"].map((width) => (
          <Skeleton key={width} width={width} height={10} />
        ))}
      </div>
    </LoadingState>
  );
}

/** A settings page arriving: its title and a few rows. */
function FormArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState label={t("loading")} className="q-form" bodyClassName="flex flex-col gap-4">
      <Skeleton width={160} height={16} />
      {["a", "b", "c"].map((key) => (
        <Skeleton key={key} shape="block" width="100%" height={52} />
      ))}
    </LoadingState>
  );
}

/** The terminal arriving: a few lines of output. */
function TerminalArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState
      label={t("loading")}
      className="q-term-main"
      bodyClassName="flex flex-col gap-2.5 p-4"
    >
      {["46%", "64%", "38%"].map((width) => (
        <Skeleton key={width} width={width} height={10} />
      ))}
    </LoadingState>
  );
}

export function IdePane() {
  const { t } = useTranslation("ide");
  return (
    <PaneLoadBoundary
      retry={ide.retry}
      failed={(retry, retrying) => (
        <main className="q-main" aria-label={t("label")} style={{ flex: 1 }}>
          <LoadFailed retry={retry} retrying={retrying} />
        </main>
      )}
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={
            <main className="q-main" aria-label={t("label")} style={{ flex: 1 }}>
              <EditorArriving />
            </main>
          }
        >
          <ide.current />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function UsagePage() {
  const { t } = useTranslation("usage");
  return (
    <PaneLoadBoundary
      retry={usage.retry}
      failed={(retry, retrying) => (
        <main className="q-main" aria-label={t("title")}>
          <LoadFailed retry={retry} retrying={retrying} />
        </main>
      )}
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={
            <main className="q-main" aria-label={t("title")}>
              <PageArriving />
            </main>
          }
        >
          <usage.current />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

/**
 * The terminal mounts hidden until opened, and stays hidden while it loads or
 * fails until then. A failure stays inside the terminal's panel, not the
 * thread screen around it.
 */
export function TerminalPanel(props: ComponentProps<typeof terminal.current>) {
  const { t } = useTranslation("thread");
  const frame = (body: ReactNode) => (
    <section aria-label={t("terminal.panel")} className={cn("q-term", props.hidden && "hidden")}>
      {body}
    </section>
  );
  return (
    <PaneLoadBoundary
      retry={terminal.retry}
      failed={(retry, retrying) =>
        frame(
          <div className="q-term-main">
            <LoadFailed retry={retry} retrying={retrying} />
          </div>,
        )
      }
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame(<TerminalArriving />)}>
          <terminal.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

/** Settings, any section; its code loads when Settings first opens. */
export function SettingsPage(props: { section?: string | undefined }) {
  const { t } = useTranslation("settings");
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={t("page.label")}>
      {body}
    </main>
  );
  return (
    <PaneLoadBoundary
      retry={settings.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={frame(
            <div className="q-page">
              <FormArriving />
            </div>,
          )}
        >
          <settings.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

/**
 * Move to project and Ask a side question (ADR-112). Nothing mounts until
 * one is asked for; while the code arrives, or when it did not, the dialog
 * already shows its title, so the person sees their click land.
 */
export function ThreadExtrasDialogs() {
  const moving = useMovingThread();
  const asking = useSideChatAsk();
  if (!moving && !asking) return null;
  const frame = (body: ReactNode) => (
    <ExtrasDialogFrame moving={moving !== null}>{body}</ExtrasDialogFrame>
  );
  return (
    <PaneLoadBoundary
      retry={threadExtras.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame(<DialogArriving />)}>
          <threadExtras.current />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

/**
 * The review of a `rein.json` (ADR-147). Nothing mounts until a review is
 * asked for; while the code arrives, or when it did not, the dialog already
 * shows its title.
 */
export function ProjectConfigReviewDialog() {
  const reviewing = useProjectConfigState((state) => state.reviewing !== null);
  if (!reviewing) return null;
  const frame = (body: ReactNode) => <ReviewDialogFrame>{body}</ReviewDialogFrame>;
  return (
    <PaneLoadBoundary
      retry={projectConfigReview.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame(<DialogArriving />)}>
          <projectConfigReview.current />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

function ReviewDialogFrame({ children }: { children: ReactNode }) {
  const { t } = useTranslation("thread");
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeReview();
      }}
    >
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>{t("projectActions.reviewDialog.title")}</DialogTitle>
        </DialogHeader>
        <DialogBody className="gap-3">{children}</DialogBody>
      </DialogContent>
    </Dialog>
  );
}

function ExtrasDialogFrame({ moving, children }: { moving: boolean; children: ReactNode }) {
  const { t } = useTranslation(["sidebar", "thread"]);
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (next) return;
        closeMoveThread();
        closeSideChatAsk();
      }}
    >
      <DialogContent size="sm">
        <DialogHeader>
          <DialogTitle>
            {moving ? t("sidebar:extras.moveTitle") : t("thread:sideChat.askTitle")}
          </DialogTitle>
        </DialogHeader>
        <DialogBody className="gap-3">{children}</DialogBody>
      </DialogContent>
    </Dialog>
  );
}

/** A dialog's form arriving: a field and a line of help. */
function DialogArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState label={t("loading")} bodyClassName="flex flex-col gap-3">
      <Skeleton shape="block" width="100%" height={36} />
      <Skeleton width="60%" height={10} />
    </LoadingState>
  );
}
