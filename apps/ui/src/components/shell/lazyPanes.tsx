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
  useEffect,
  useRef,
} from "react";
import { useTranslation } from "react-i18next";

import { LoadingState, Skeleton, SkeletonText } from "@/components/ui/skeleton";
import { closeSideChatAsk, useSideChatAsk } from "@/features/sideChats/sideChatStore";
import { closeMoveThread, useMovingThread } from "@/features/threads/extras";
import { ensureNamespaces, type Namespace } from "@/lib/i18n";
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
 * included) and the Move to project and side question dialogs.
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
  /** Starts loading the chunk in the background (e.g. on hover or idle). */
  preload: () => void;
};

export function lazyPane<P>(
  load: () => Promise<ComponentType<P> | undefined>,
  namespaces: readonly Namespace[] = [],
): LazyPane<P> {
  const imported = async () => {
    let loaded: ComponentType<P> | undefined;
    try {
      const [component] = await Promise.all([load(), ensureNamespaces(namespaces)]);
      loaded = component;
    } catch (error) {
      throw new PaneLoadError(error);
    }
    // Vite resolves a failed import to nothing once a reload is under way.
    if (!loaded) throw new PaneLoadError(undefined);
    return { default: loaded };
  };
  let preloaded = false;
  const pane: LazyPane<P> = {
    current: lazy(imported),
    retry: async () => {
      const ready = await imported();
      pane.current = lazy(async () => ready);
    },
    preload: () => {
      if (preloaded) return;
      preloaded = true;
      void Promise.all([load(), ensureNamespaces(namespaces)]).catch(() => {
        preloaded = false;
      });
    },
  };
  return pane;
}

const ide = lazyPane(
  () => import("@/features/ide/IdePane").then((module) => module?.IdePane),
  ["ide", "dialogs"],
);
const usage = lazyPane(
  () => import("@/features/usage/UsagePage").then((module) => module?.UsagePage),
  ["usage", "dialogs"],
);
const terminal = lazyPane(
  () => import("@/features/terminal/TerminalPanel").then((module) => module?.TerminalPanel),
  ["commands"],
);
const settings = lazyPane<{ section?: string | undefined }>(
  () => import("@/components/pages/SettingsPage").then((module) => module?.SettingsPage),
  ["settings", "commands", "dialogs", "library", "memory", "pairing", "usage"],
);
const threadExtras = lazyPane(
  () =>
    import("@/features/threads/ThreadExtrasDialogs").then((module) => module?.ThreadExtrasDialogs),
  ["dialogs"],
);
const pullRequests = lazyPane(
  () => import("@/features/forge/PullRequestsPage").then((module) => module?.PullRequestsPage),
  ["pullRequests", "dialogs"],
);
const issues = lazyPane(
  () => import("@/features/issues/IssuesPage").then((module) => module?.IssuesPage),
  ["issues", "dialogs"],
);
const mcpPage = lazyPane(
  () => import("@/features/mcp/McpPage").then((module) => module?.McpPage),
  ["library", "dialogs", "settings"],
);
const skillsPage = lazyPane(
  () => import("@/features/skills/SkillsPage").then((module) => module?.SkillsPage),
  ["library", "dialogs", "settings"],
);
const memory = lazyPane<{ path: string }>(
  () => import("@/features/memory/MemoryPage").then((module) => module?.MemoryPage),
  ["memory", "dialogs", "settings"],
);
const pairing = lazyPane(
  () => import("@/components/pages/PairingPage").then((module) => module?.PairingPage),
  ["pairing", "settings"],
);
const addComputer = lazyPane(
  () => import("@/features/remote/AddComputerPage").then((module) => module?.AddComputerPage),
  ["pairing", "settings"],
);
const approveComputer = lazyPane(
  () =>
    import("@/features/remote/ApproveComputerPage").then((module) => module?.ApproveComputerPage),
  ["pairing", "settings"],
);
const welcome = lazyPane(
  () => import("@/features/welcome/WelcomePage").then((module) => module?.WelcomePage),
  ["welcome", "settings", "dialogs"],
);
const rightPanel = lazyPane(
  () => import("@/components/panel/RightPanel").then((module) => module?.RightPanel),
  ["ide", "preview", "dialogs"],
);
const previewPanel = lazyPane(
  () => import("@/features/preview/PreviewPanel").then((module) => module?.PreviewPanel),
  ["preview"],
);
const threadPane = lazyPane(
  () => import("@/components/thread/ThreadPane").then((module) => module?.ThreadPane),
  ["composer", "dialogs", "commands", "memory", "usage", "pullRequests"],
);
const newThreadView = lazyPane(
  () => import("@/features/newThread/NewThreadView").then((module) => module?.NewThreadView),
  ["composer", "dialogs", "commands"],
);

export const preloadPanes = {
  ide: ide.preload,
  usage: usage.preload,
  terminal: terminal.preload,
  settings: settings.preload,
  pullRequests: pullRequests.preload,
  issues: issues.preload,
  mcp: mcpPage.preload,
  skills: skillsPage.preload,
  memory: memory.preload,
  rightPanel: rightPanel.preload,
  thread: threadPane.preload,
  newThread: newThreadView.preload,
};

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
  return (
    <PaneLoadBoundary
      retry={ide.retry}
      failed={(retry, retrying) => (
        <main className="q-main" aria-label="IDE" style={{ flex: 1 }}>
          <LoadFailed retry={retry} retrying={retrying} />
        </main>
      )}
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={
            <main className="q-main" aria-label="IDE" style={{ flex: 1 }}>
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
  const { t } = useTranslation("sidebar");
  return (
    <PaneLoadBoundary
      retry={usage.retry}
      failed={(retry, retrying) => (
        <main className="q-main" aria-label={t("footer.usage")}>
          <LoadFailed retry={retry} retrying={retrying} />
        </main>
      )}
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={
            <main className="q-main" aria-label={t("footer.usage")}>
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
  const { t } = useTranslation("sidebar");
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={t("footer.settings")}>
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

function ExtrasDialogFrame({ moving, children }: { moving: boolean; children: ReactNode }) {
  const { t } = useTranslation(["sidebar", "thread", "common"]);
  const dialogRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    dialogRef.current?.focus({ preventScroll: true });
  }, []);
  const close = () => {
    closeMoveThread();
    closeSideChatAsk();
  };
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center p-4">
      <button
        type="button"
        className="fixed inset-0 bg-scrim/60"
        aria-label={t("common:close")}
        onClick={close}
      />
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        tabIndex={-1}
        className="relative z-10 w-full max-w-sm rounded-xl border border-line bg-bg-raised p-5 shadow-dialog outline-none"
        onKeyDown={(event) => {
          if (event.key !== "Escape") return;
          event.stopPropagation();
          close();
        }}
      >
        <h2 className="mb-3 text-title font-semibold text-fg">
          {moving ? t("sidebar:extras.moveTitle") : t("thread:sideChat.askTitle")}
        </h2>
        <div className="flex flex-col gap-3">{children}</div>
      </div>
    </div>
  );
}

/** Matches `ThreadPane`'s own loading skeleton so switching from chunk-load to data-load never flashes. */
function ThreadArriving() {
  const { t } = useTranslation("thread");
  return (
    <>
      <header className="q-th-head">
        <div className="q-th-titles q-skel-wait">
          <Skeleton height={12} className="mb-2 w-60" />
          <Skeleton height={10} className="w-90 max-w-full" />
        </div>
        <div className="q-th-state q-skel-wait">
          <Skeleton width={72} height={10} />
        </div>
      </header>
      <LoadingState label={t("pane.loading")} className="q-stream">
        <div className="q-col">
          <div style={{ display: "flex", justifyContent: "flex-end", marginBottom: 32 }}>
            <Skeleton shape="block" width="58%" height={62} style={{ borderRadius: 12 }} />
          </div>
          <Skeleton width={240} height={12} style={{ marginBottom: 10 }} />
          <Skeleton width="92%" height={10} style={{ marginBottom: 10 }} />
          <Skeleton width="84%" height={10} style={{ marginBottom: 10 }} />
          <Skeleton width="66%" height={10} style={{ marginBottom: 14 }} />
          <Skeleton shape="block" width="100%" height={76} style={{ marginBottom: 22 }} />
          <Skeleton width="88%" height={10} style={{ marginBottom: 10 }} />
          <Skeleton width="72%" height={10} />
        </div>
      </LoadingState>
      <div className="q-dock">
        <div className="q-col q-skel-wait" aria-hidden>
          <Skeleton shape="block" height={84} style={{ borderRadius: 12, opacity: 0.6 }} />
        </div>
      </div>
    </>
  );
}

export function ThreadPane(props: ComponentProps<typeof threadPane.current>) {
  const { t } = useTranslation("thread");
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={t("pane.loading")}>
      {body}
    </main>
  );
  return (
    <PaneLoadBoundary
      retry={threadPane.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame(<ThreadArriving />)}>
          <threadPane.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function NewThreadView() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={newThreadView}
      props={{}}
      label={t("newThread")}
      skeleton={<div className="q-center-empty" />}
    />
  );
}

/** The right panel arriving: its tab strip and a list of rows. */
function RightPanelArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState
      label={t("loading")}
      className="flex min-h-0 flex-1 flex-col"
      bodyClassName="flex flex-col gap-3 p-4"
    >
      <div className="flex gap-3">
        <Skeleton width={56} height={12} />
        <Skeleton width={44} height={12} />
        <Skeleton width={52} height={12} />
      </div>
      {["72%", "58%", "84%", "64%"].map((width) => (
        <Skeleton key={width} width={width} height={10} />
      ))}
    </LoadingState>
  );
}

/** A list page arriving: its heading and a few rows. */
function ListPageArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState label={t("loading")} className="q-page" bodyClassName="q-wrap">
      <div className="flex flex-col gap-3">
        <Skeleton width={140} height={16} />
        {["a", "b", "c", "d"].map((key) => (
          <Skeleton key={key} shape="block" width="100%" height={48} />
        ))}
      </div>
    </LoadingState>
  );
}

/** A full-area lazy page using a consistent main landmark, skeleton and Retry. */
function LazyMainPage<P extends object>({
  pane,
  props,
  label,
  skeleton,
}: {
  pane: LazyPane<P>;
  props: P;
  label: string;
  skeleton: ReactNode;
}) {
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={label}>
      {body}
    </main>
  );
  return (
    <PaneLoadBoundary
      retry={pane.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame(skeleton)}>
          <pane.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function PullRequestsPage() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={pullRequests}
      props={{}}
      label={t("footer.pr")}
      skeleton={<ListPageArriving />}
    />
  );
}

export function IssuesPage() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={issues}
      props={{}}
      label={t("footer.issues")}
      skeleton={<ListPageArriving />}
    />
  );
}

export function LibraryPage({ path }: { path?: string }) {
  const { t } = useTranslation("sidebar");
  const skillsPath = path?.replace(/\/+$/, "").endsWith("/skills") ?? false;
  return (
    <LazyMainPage
      pane={skillsPath ? skillsPage : mcpPage}
      props={{}}
      label={t("footer.settings")}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

export function MemoryPage({ path }: { path: string }) {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={memory}
      props={{ path }}
      label={t("footer.memory")}
      skeleton={<ListPageArriving />}
    />
  );
}

export function PairingPage() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={pairing}
      props={{}}
      label={t("hosts.title")}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

export function AddComputerPage() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={addComputer}
      props={{}}
      label={t("hosts.title")}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

export function ApproveComputerPage() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={approveComputer}
      props={{}}
      label={t("hosts.title")}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

export function WelcomePage() {
  const { t } = useTranslation("common");
  return (
    <LazyMainPage
      pane={welcome}
      props={{}}
      label={t("loading")}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

export function RightPanel(props: ComponentProps<typeof rightPanel.current>) {
  const { t } = useTranslation("thread");
  const frame = (body: ReactNode) => (
    <aside className="q-rp" aria-label={t("panel.label")}>
      {body}
    </aside>
  );
  return (
    <PaneLoadBoundary
      retry={rightPanel.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame(<RightPanelArriving />)}>
          <rightPanel.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function PreviewPanel(props: ComponentProps<typeof previewPanel.current>) {
  const { t } = useTranslation("thread");
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={t("panel.preview")}>
      {body}
    </main>
  );
  return (
    <PaneLoadBoundary
      retry={previewPanel.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame(<PageArriving />)}>
          <previewPanel.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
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
