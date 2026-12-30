import { CircleAlertIcon, RefreshCwIcon } from "lucide-react";
import {
  Component,
  type ComponentProps,
  type ComponentType,
  createElement,
  type ErrorInfo,
  type LazyExoticComponent,
  lazy,
  type ReactNode,
  type RefObject,
  Suspense,
  useEffect,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { EmptyState } from "@/components/common/EmptyState";
import { ModalLoadFailed, PendingModalFrame } from "@/components/shell/PendingModalFrame";
import { PhoneBackBar, PhoneThreadBar } from "@/components/shell/PhoneBack";
import { PhoneSettingsBack } from "@/components/shell/PhoneNav";
import {
  ThreadLoadClockProvider,
  ThreadLoadingSkeleton,
} from "@/components/thread/ThreadSkeletons";
import { LoadingState, Skeleton, SkeletonText } from "@/components/ui/skeleton";
import { closeReview, useProjectConfigState } from "@/features/projectConfig/runs";
import { closeSideChatAsk, useSideChatAsk } from "@/features/sideChats/sideChatStore";
import { showComputerMove, useComputerMove } from "@/features/threads/computerMove";
import { closeMoveThread, useMovingThread } from "@/features/threads/extras";
import { closeGroupDialog, useGroupDialog } from "@/features/threads/groupDialogs";
import { askToRunSetup, useSetupAsked } from "@/features/worktrees/worktreeSetup";
import { useIsPhone } from "@/hooks/use-media-query";
import { focusOpener } from "@/lib/focus";
import { type Namespace, namespaceLoads } from "@/lib/i18n";
import { useBackLayer } from "@/lib/platform/backStack";
import { followImport, reloadPage } from "@/lib/platform/staleChunks";
import { closeNewThread } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { RegionBoundary } from "./ErrorBoundaries";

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
 * A lazily loaded screen that can be imported again. Once its code is in
 * (after a preload, a first open or a Retry) `current` renders it straight
 * away, without suspending, so a warmed dialog opens on its first frame and
 * no keystroke lands on a placeholder. Until then `current` suspends on the
 * import. React keeps a rejected lazy import for good, so `reset` swaps in a
 * fresh one for the next attempt.
 */
export type LazyPane<P> = {
  current: ComponentType<P>;
  /** Tells this pane from the others: the key of the boundary around it. */
  id: number;
  /** The screen itself once its code is in, else null. Read by `LoadedPane`. */
  ready: () => ComponentType<P> | null;
  /** Asks for the code now, for a person: resolves once it is in, rejects if it is not. */
  retry: () => Promise<void>;
  /** Discards a cached rejected import so the next open tries afresh. */
  reset: () => void;
  /**
   * Starts loading the chunk in the background (e.g. on hover, idle, or OTA
   * probation). A failure never reloads the page, unless somebody opens the
   * screen meanwhile.
   */
  preload: () => Promise<void>;
};

let lastPaneId = 0;

export function lazyPane<P>(
  load: () => Promise<ComponentType<P> | undefined>,
  namespaces: readonly Namespace[] = [],
): LazyPane<P> {
  let ready: ComponentType<P> | null = null;
  /** The load on its way, and whether somebody waits for it by now. */
  let inFlight: { code: Promise<ComponentType<P>>; wanted: boolean } | null = null;
  const start = () => {
    const attempt = { wanted: false };
    const code = (async () => load())();
    const texts = namespaceLoads(namespaces);
    for (const part of [code, ...texts]) followImport(part, () => attempt.wanted);
    const all = (async () => {
      let loaded: ComponentType<P> | undefined;
      try {
        [loaded] = await Promise.all([code, ...texts]);
      } catch (error) {
        throw new PaneLoadError(error);
      }
      // Vite resolves a failed import to nothing once a reload is under way.
      if (!loaded) throw new PaneLoadError(undefined);
      ready = loaded;
      return loaded;
    })();
    const started = Object.assign(attempt, { code: all });
    all.catch(() => {
      if (inFlight === started) inFlight = null;
    });
    return started;
  };
  const imported = (): Promise<ComponentType<P>> => {
    if (ready) return Promise.resolve(ready);
    inFlight ??= start();
    return inFlight.code;
  };
  const demanded = (): Promise<ComponentType<P>> => {
    const code = imported();
    if (inFlight) inFlight.wanted = true;
    return code;
  };
  let pending: LazyExoticComponent<ComponentType<P>> = lazy(async () => ({
    default: await demanded(),
  }));
  // biome-ignore lint/correctness/noComponentHookFactories: one component per loader, made once at module load (every `lazyPane` call is top-level), so its identity never changes between renders.
  function Pane(props: P) {
    const Loaded = ready;
    if (Loaded) return createElement(Loaded as ComponentType<object>, props as object);
    return createElement(pending as unknown as ComponentType<object>, props as object);
  }
  return {
    current: Pane,
    id: ++lastPaneId,
    ready: () => ready,
    retry: async () => {
      await demanded();
    },
    reset: () => {
      if (ready) return;
      inFlight = null;
      pending = lazy(async () => ({ default: await demanded() }));
    },
    preload: async () => {
      await imported();
    },
  };
}

/**
 * A lazy screen in its place: `fallback` until its code is in, then the screen
 * in the same frame. A failed import goes to the `PaneLoadBoundary` around it.
 *
 * It loads from state, not by suspending: once React has shown a Suspense
 * fallback it keeps it for at least 300 ms, so a first opened terminal or page
 * stood on its skeleton well after its code had arrived. The Suspense inside is
 * for what the screen itself may wait on.
 */
export function LoadedPane<P extends object>({
  pane,
  props,
  fallback,
}: {
  pane: LazyPane<P>;
  props: P;
  fallback: ReactNode;
}) {
  // The first render asks for the code, so nothing waits for the paint.
  const [load, setLoad] = useState<{ pane: LazyPane<P>; error: unknown } | null>(() => {
    if (pane.ready() === null) void pane.retry().catch(() => undefined);
    return null;
  });
  const Loaded = pane.ready();
  const drawn = Loaded !== null;
  useEffect(() => {
    // Its code is in: there is nothing to wait for.
    if (drawn) return;
    let mounted = true;
    pane.retry().then(
      () => {
        if (mounted) setLoad({ pane, error: null });
      },
      (error: unknown) => {
        if (mounted) setLoad({ pane, error });
      },
    );
    return () => {
      mounted = false;
    };
  }, [pane, drawn]);
  if (load?.pane === pane && load.error) throw load.error;
  return (
    <Suspense fallback={fallback}>
      {Loaded ? createElement(Loaded as ComponentType<object>, props) : fallback}
    </Suspense>
  );
}

/**
 * Loads a screen's code when a pointer rests on, or focus reaches, the control
 * that opens it, so the press shows the screen at once. Never on a connection
 * that asks to save data.
 */
export function warmOn(preload: () => Promise<void>) {
  const warm = () => {
    if (savesData()) return;
    void preload().catch(() => undefined);
  };
  return { onPointerEnter: warm, onFocus: warm };
}

/** Whether the person asked the browser to save data. */
export function savesData(): boolean {
  if (typeof navigator === "undefined") return false;
  const network = (navigator as Navigator & { connection?: { saveData?: boolean } }).connection;
  return network?.saveData === true;
}

/**
 * The i18n namespaces each lazy screen needs before its first render. Each
 * loader awaits its list with the code, so a screen never shows a raw key.
 * Tests preload from these lists, and `scripts/bundle-report.mjs` checks that
 * every lazy namespace a screen's static code reads is in its list
 * (docs/performance.md).
 */
export const PANE_NAMESPACES = {
  ide: ["thread", "ide", "dialogs", "composer", "memory", "instructions", "pullRequests", "issues"],
  usage: ["usage", "dialogs"],
  terminal: ["thread", "commands"],
  settings: [
    "thread",
    "settings",
    "commands",
    "dialogs",
    "library",
    "memory",
    "instructions",
    "pairing",
    "usage",
    "secrets",
    "sync",
  ],
  threadExtras: ["thread", "dialogs"],
  pullRequests: ["thread", "pullRequests", "dialogs"],
  issues: ["thread", "issues", "dialogs"],
  mcpPage: ["library", "dialogs", "settings"],
  skillsPage: ["library", "dialogs", "settings"],
  workflowsPage: ["thread", "workflows", "settings"],
  memory: ["memory", "dialogs", "settings"],
  pairing: ["pairing", "settings"],
  addComputer: ["pairing", "settings"],
  addSsh: ["ssh"],
  sshComputers: ["ssh"],
  approveComputer: ["pairing", "settings"],
  welcome: ["welcome", "settings", "dialogs"],
  rightPanel: ["thread", "ide", "preview", "dialogs", "memory", "composer"],
  previewPanel: ["thread", "preview", "ide"],
  browser: ["thread", "browser", "preview", "composer"],
  devicePanel: ["devices"],
  threadPane: [
    "thread",
    "composer",
    "dialogs",
    "commands",
    "memory",
    "instructions",
    "usage",
    "pullRequests",
    "issues",
    "ide",
    "secrets",
    "navigation",
  ],
  newThreadView: ["thread", "composer", "dialogs", "commands", "navigation"],
  conversationWindowAway: ["navigation"],
} as const satisfies Record<string, readonly Namespace[]>;

const ide = lazyPane(
  () => import("@/features/ide/IdePane").then((module) => module?.IdePane),
  PANE_NAMESPACES.ide,
);
const usage = lazyPane(
  () => import("@/features/usage/UsagePage").then((module) => module?.UsagePage),
  PANE_NAMESPACES.usage,
);
const terminal = lazyPane(
  () => import("@/features/terminal/TerminalPanel").then((module) => module?.TerminalPanel),
  PANE_NAMESPACES.terminal,
);
const settings = lazyPane<{ section?: string | undefined }>(
  () => import("@/components/pages/SettingsPage").then((module) => module?.SettingsPage),
  PANE_NAMESPACES.settings,
);
const threadExtras = lazyPane(
  () =>
    import("@/features/threads/ThreadExtrasDialogs").then((module) => module?.ThreadExtrasDialogs),
  PANE_NAMESPACES.threadExtras,
);
// The rein.json review (ADR-147) rides in the thread extras chunk.
const projectConfigReview = lazyPane(
  () =>
    import("@/features/threads/ThreadExtrasDialogs").then(
      (module) => module?.ProjectConfigReviewDialog,
    ),
  PANE_NAMESPACES.threadExtras,
);
const pullRequests = lazyPane(
  () => import("@/features/forge/PullRequestsPage").then((module) => module?.PullRequestsPage),
  PANE_NAMESPACES.pullRequests,
);
const issues = lazyPane(
  () => import("@/features/issues/IssuesPage").then((module) => module?.IssuesPage),
  PANE_NAMESPACES.issues,
);
const mcpPage = lazyPane(
  () => import("@/features/mcp/McpPage").then((module) => module?.McpPage),
  PANE_NAMESPACES.mcpPage,
);
const skillsPage = lazyPane(
  () => import("@/features/skills/SkillsPage").then((module) => module?.SkillsPage),
  PANE_NAMESPACES.skillsPage,
);
const workflowsPage = lazyPane<{ path: string }>(
  () => import("@/features/workflows/WorkflowsPage").then((module) => module?.WorkflowsPage),
  PANE_NAMESPACES.workflowsPage,
);
const memory = lazyPane<{ path: string }>(
  () => import("@/features/memory/MemoryPage").then((module) => module?.MemoryPage),
  PANE_NAMESPACES.memory,
);
const pairing = lazyPane(
  () => import("@/components/pages/PairingPage").then((module) => module?.PairingPage),
  PANE_NAMESPACES.pairing,
);
const addComputer = lazyPane(
  () => import("@/features/remote/AddComputerPage").then((module) => module?.AddComputerPage),
  PANE_NAMESPACES.addComputer,
);
const addSsh = lazyPane(
  () => import("@/features/ssh/AddSshPage").then((module) => module?.AddSshPage),
  PANE_NAMESPACES.addSsh,
);
const sshComputers = lazyPane(
  () => import("@/features/ssh/SshComputersSection").then((module) => module?.SshComputersSection),
  PANE_NAMESPACES.sshComputers,
);
const approveComputer = lazyPane(
  () =>
    import("@/features/remote/ApproveComputerPage").then((module) => module?.ApproveComputerPage),
  PANE_NAMESPACES.approveComputer,
);
const welcome = lazyPane(
  () => import("@/features/welcome/WelcomePage").then((module) => module?.WelcomePage),
  PANE_NAMESPACES.welcome,
);
const rightPanel = lazyPane(
  () => import("@/components/panel/RightPanel").then((module) => module?.RightPanel),
  PANE_NAMESPACES.rightPanel,
);
const previewPanel = lazyPane(
  () => import("@/features/preview/PreviewPanel").then((module) => module?.PreviewPanel),
  PANE_NAMESPACES.previewPanel,
);
const browserPane = lazyPane(
  () => import("@/features/browser/BrowserPane").then((module) => module?.BrowserPane),
  PANE_NAMESPACES.browser,
);
const devicePanel = lazyPane(
  () => import("@/features/devices/DevicePanel").then((module) => module?.DevicePanel),
  PANE_NAMESPACES.devicePanel,
);
const threadPane = lazyPane(
  () => import("@/components/thread/ThreadPane").then((module) => module?.ThreadPane),
  PANE_NAMESPACES.threadPane,
);
const newThreadView = lazyPane(
  () => import("@/features/newThread/NewThreadView").then((module) => module?.NewThreadView),
  PANE_NAMESPACES.newThreadView,
);
const conversationWindowAway = lazyPane(
  () =>
    import("@/features/conversationWindow/ConversationWindowAway").then(
      (module) => module?.ConversationWindowAway,
    ),
  PANE_NAMESPACES.conversationWindowAway,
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
  threadExtras: threadExtras.preload,
  newThread: newThreadView.preload,
};

/**
 * The element that opened a lazy modal, kept from the moment `open` turns
 * true until the modal is closed: through the pending frame, an error frame,
 * Retry and the real dialog. Read during render, before any frame or dialog
 * takes focus. After a close, if focus was lost (it sits on the body because
 * the surface that held it went away), it goes back to the opener.
 */
export function useModalOpener(open: boolean): RefObject<HTMLElement | null> {
  const opener = useRef<HTMLElement | null>(null);
  const wasOpen = useRef(false);
  if (open && !wasOpen.current && typeof document !== "undefined") {
    const active = document.activeElement;
    opener.current = active instanceof HTMLElement && active !== document.body ? active : null;
  }
  wasOpen.current = open;
  useEffect(() => {
    if (open) return;
    const timer = returnFocusIfLost(opener.current);
    return () => window.clearTimeout(timer);
  }, [open]);
  return opener;
}

/**
 * After a modal closes, puts focus back on `opener` if it was lost: the
 * surface that held it went away and left it on the body. A real dialog that
 * opened behind a pending frame recorded the frame, not the opener, as where
 * focus returns, so this finishes its job. Focus the person moved on purpose
 * is left alone.
 */
export function returnFocusIfLost(opener: HTMLElement | null): number | undefined {
  if (!opener) return undefined;
  return window.setTimeout(() => {
    const active = document.activeElement;
    if (opener.isConnected && (!active || active === document.body)) {
      focusOpener(opener);
    }
  });
}

/** Reloads the page; replaced in tests. */
export const pageReload = { run: () => reloadPage() };

type BoundaryProps = {
  /** What fills the screen's place when its code did not load. */
  failed: (retry: () => void, retrying: boolean) => ReactNode;
  children: (attempt: number) => ReactNode;
  retry: () => Promise<void>;
  /** Changing this key clears a caught error (e.g. closing and reopening a dialog). */
  resetKey?: number | undefined;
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

  override componentDidUpdate(prevProps: BoundaryProps): void {
    if (prevProps.resetKey !== this.props.resetKey && this.state.error) {
      this.setState((state) => ({ error: null, attempt: state.attempt + 1, retrying: false }));
    }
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
      () => {
        pageReload.run();
        // The person may have stayed: Retry works again.
        this.setState({ retrying: false });
      },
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
    <EmptyState
      fill
      tone="error"
      role="alert"
      icon={CircleAlertIcon}
      title={t("paneLoadFailed.title")}
      description={t("paneLoadFailed.body")}
      action={
        <button type="button" className="q-btn primary" onClick={retry} disabled={retrying}>
          <RefreshCwIcon
            className={cn("q-icon s14", retrying && "q-spin")}
            strokeWidth={1.5}
            aria-hidden
          />
          {t("retry")}
        </button>
      }
    />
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
    <LoadingState label={t("loading")} bodyClassName="flex flex-col gap-2.5 p-4">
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
        <LoadedPane
          key={attempt}
          pane={ide}
          props={{}}
          fallback={
            <main className="q-main" aria-label="IDE" style={{ flex: 1 }}>
              <EditorArriving />
            </main>
          }
        />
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
        <LoadedPane
          key={attempt}
          pane={usage}
          props={{}}
          fallback={
            <main className="q-main" aria-label={t("footer.usage")}>
              <PageArriving />
            </main>
          }
        />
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
  const { t } = useTranslation("threadShell");
  // On a phone the terminal covers the thread, from the press that opens it:
  // Back closes it, whether its code is here yet or not (ADR-260).
  useBackLayer(useIsPhone() && !props.hidden, props.onClose);
  const frame = (body: ReactNode) => (
    <section aria-label={t("terminal.panel")} className={cn("q-term", props.hidden && "hidden")}>
      <div className="q-term-main">
        <PhoneBackBar
          label={t("terminal.thread")}
          ariaLabel={t("terminal.back")}
          onBack={props.onClose}
        />
        {body}
      </div>
    </section>
  );
  return (
    <PaneLoadBoundary
      retry={terminal.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <LoadedPane
          key={attempt}
          pane={terminal}
          props={props}
          fallback={frame(<TerminalArriving />)}
        />
      )}
    </PaneLoadBoundary>
  );
}

/** Settings, any section; its code loads when Settings first opens. */
export function SettingsPage(props: { section?: string | undefined }) {
  const { t } = useTranslation("sidebar");
  // The page's own way back on a phone (SettingsPage.tsx), so its title does not
  // drop by a nav bar when the code arrives.
  const bar = useIsPhone() && props.section !== undefined && props.section !== "hosts";
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={t("footer.settings")}>
      {bar ? (
        <div className="q-ph-nav">
          <PhoneSettingsBack />
          <span className="ttl" />
          <span />
        </div>
      ) : null}
      {body}
    </main>
  );
  return (
    <PaneLoadBoundary
      retry={settings.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <LoadedPane
          key={attempt}
          pane={settings}
          props={props}
          fallback={frame(
            <div className="q-page">
              <FormArriving />
            </div>,
          )}
        />
      )}
    </PaneLoadBoundary>
  );
}

/**
 * Move to project and Ask a side question (ADR-112), the thread group
 * dialogs (ADR-145) and Run setup (ADR-266). Nothing mounts until one is asked for; while the code
 * arrives, or when it did not, the dialog already shows its title, so the
 * person sees their click land.
 */
export function ThreadExtrasDialogs() {
  const { t } = useTranslation(["sidebar", "threadShell"]);
  const moving = useMovingThread();
  const computer = useComputerMove();
  const asking = useSideChatAsk();
  const grouping = useGroupDialog();
  const setup = useSetupAsked();
  const opener = useModalOpener(Boolean(computer || moving || asking || grouping || setup));
  if (!computer && !moving && !asking && !grouping && !setup) return null;
  const title = computer
    ? t("sidebar:computerMove.title")
    : moving
      ? t("sidebar:extras.moveTitle")
      : asking
        ? t("threadShell:sideChat.askTitle")
        : setup
          ? t("threadShell:worktreeSetup.title")
          : grouping?.kind === "rename"
            ? t("sidebar:groups.renameDialog.title")
            : grouping?.kind === "unpin"
              ? t("sidebar:groups.unpin")
              : t("sidebar:groups.dialog.addTitle");
  const close = () => {
    showComputerMove(null);
    closeMoveThread();
    closeSideChatAsk();
    closeGroupDialog();
    askToRunSetup(null);
  };
  const dismissError = () => {
    threadExtras.reset();
    close();
  };
  return (
    <RegionBoundary region="thread-extras-dialog" fallback="hidden" onFail={close}>
      <PaneLoadBoundary
        retry={threadExtras.retry}
        failed={(retry, retrying) => (
          <PendingModalFrame title={title} onClose={dismissError} opener={opener}>
            <ModalLoadFailed retry={retry} retrying={retrying} />
          </PendingModalFrame>
        )}
      >
        {(attempt) => (
          <LoadedPane
            key={attempt}
            pane={threadExtras}
            props={{}}
            fallback={
              <PendingModalFrame title={title} onClose={close} opener={opener}>
                <DialogArriving />
              </PendingModalFrame>
            }
          />
        )}
      </PaneLoadBoundary>
    </RegionBoundary>
  );
}

/**
 * The review of a `rein.json` (ADR-147). Nothing mounts until a review is
 * asked for; while the code arrives, or when it did not, the dialog already
 * shows its title. The review rides in the thread extras chunk, so it awaits
 * the same namespaces.
 */
export function ProjectConfigReviewDialog() {
  const { t } = useTranslation("threadShell");
  const reviewing = useProjectConfigState((state) => state.reviewing !== null);
  const opener = useModalOpener(reviewing);
  if (!reviewing) return null;
  const title = t("projectActions.reviewDialog.title");
  const dismissError = () => {
    projectConfigReview.reset();
    closeReview();
  };
  return (
    <RegionBoundary region="project-review-dialog" fallback="hidden" onFail={closeReview}>
      <PaneLoadBoundary
        retry={projectConfigReview.retry}
        failed={(retry, retrying) => (
          <PendingModalFrame title={title} onClose={dismissError} opener={opener}>
            <ModalLoadFailed retry={retry} retrying={retrying} />
          </PendingModalFrame>
        )}
      >
        {(attempt) => (
          <LoadedPane
            key={attempt}
            pane={projectConfigReview}
            props={{}}
            fallback={
              <PendingModalFrame title={title} onClose={closeReview} opener={opener}>
                <DialogArriving />
              </PendingModalFrame>
            }
          />
        )}
      </PaneLoadBoundary>
    </RegionBoundary>
  );
}

export function ThreadPane(props: ComponentProps<typeof threadPane.current>) {
  const { t } = useTranslation("threadShell");
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={t("pane.loading")}>
      <PhoneThreadBar />
      {body}
    </main>
  );
  return (
    <ThreadLoadClockProvider>
      <PaneLoadBoundary
        retry={threadPane.retry}
        failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
      >
        {(attempt) => (
          <LoadedPane
            key={attempt}
            pane={threadPane}
            props={props}
            fallback={frame(
              <ThreadLoadingSkeleton key={props.threadId} threadId={props.threadId} />,
            )}
          />
        )}
      </PaneLoadBoundary>
    </ThreadLoadClockProvider>
  );
}

/** Matches the home draft's hero heading and composer footprint so opening a draft never flashes blank. */
function NewThreadArriving() {
  const { t } = useTranslation(["shell", "common"]);
  return (
    <div className="q-center-empty">
      <div className="flex w-full max-w-[680px] flex-col items-center gap-6 px-4 pb-[10vh]">
        <h1 className="q-hero-title text-balance text-center">{t("shell:start.chatTitle")}</h1>
        <LoadingState
          label={t("common:loading")}
          className="w-full"
          bodyClassName="flex w-full flex-col gap-3"
        >
          <Skeleton shape="block" width="100%" height={116} style={{ borderRadius: 16 }} />
          <div className="flex items-center justify-between gap-2 px-1">
            <div className="flex gap-2">
              <Skeleton shape="block" width={92} height={24} style={{ borderRadius: 8 }} />
              <Skeleton shape="block" width={76} height={24} style={{ borderRadius: 8 }} />
            </div>
            <Skeleton shape="block" width={64} height={28} style={{ borderRadius: 8 }} />
          </div>
        </LoadingState>
      </div>
    </div>
  );
}

export function NewThreadView() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={newThreadView}
      props={{}}
      label={t("newThread")}
      bar={<PhoneBackBar onBack={() => closeNewThread()} />}
      skeleton={<NewThreadArriving />}
    />
  );
}

/** A conversation's own window while no thread is open in it. */
export function ConversationWindowAway() {
  const { t } = useTranslation("common");
  return (
    <LazyMainPage pane={conversationWindowAway} props={{}} label={t("loading")} skeleton={null} />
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
  bar,
  skeleton,
}: {
  pane: LazyPane<P>;
  props: P;
  label: string;
  /** The way back while the page is not here, for one with no phone tab bar under it. */
  bar?: ReactNode;
  skeleton: ReactNode;
}) {
  const frame = (body: ReactNode) => (
    <main className="q-main" aria-label={label}>
      {bar}
      {body}
    </main>
  );
  return (
    // One place in the tree can show one page after another (MCP servers, then
    // Skills): what one of them is waiting for, or failed at, is not the other's.
    <PaneLoadBoundary
      key={pane.id}
      retry={pane.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <LoadedPane key={attempt} pane={pane} props={props} fallback={frame(skeleton)} />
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
  const clean = path?.replace(/\/+$/, "") ?? "";
  // Workflows (ADR-152) load on first open, with their strings.
  if (clean === "/library/workflows" || clean.startsWith("/library/workflows/")) {
    return (
      <LazyMainPage
        pane={workflowsPage}
        props={{ path: clean }}
        label={t("settingsNav.workflows")}
        skeleton={
          <div className="q-page">
            <FormArriving />
          </div>
        }
      />
    );
  }
  const skillsPath = clean.endsWith("/skills");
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
      label={t("settingsNav.sections.memory")}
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
      bar={<PhoneBackBar />}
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
      bar={<PhoneBackBar />}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

/** Add over SSH (ADR-142), the desktop's own way to add a computer. */
export function AddSshPage() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={addSsh}
      props={{}}
      label={t("hosts.title")}
      bar={<PhoneBackBar />}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

/**
 * Settings → Hosts → Over SSH (ADR-142), loaded with its own strings when
 * the desktop's Hosts page shows it. A failed load stays in its group.
 */
export function SshComputersSection() {
  return (
    <PaneLoadBoundary
      retry={sshComputers.retry}
      failed={(retry, retrying) => (
        <div className="q-group">
          <LoadFailed retry={retry} retrying={retrying} />
        </div>
      )}
    >
      {(attempt) => (
        <LoadedPane
          key={attempt}
          pane={sshComputers}
          props={{}}
          fallback={
            <div className="q-group">
              <Skeleton width="40%" height={12} />
            </div>
          }
        />
      )}
    </PaneLoadBoundary>
  );
}

export function ApproveComputerPage() {
  const { t } = useTranslation("sidebar");
  return (
    <LazyMainPage
      pane={approveComputer}
      props={{}}
      label={t("hosts.title")}
      bar={<PhoneBackBar />}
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
      bar={<PhoneBackBar />}
      skeleton={
        <div className="q-page">
          <FormArriving />
        </div>
      }
    />
  );
}

export function RightPanel(props: ComponentProps<typeof rightPanel.current>) {
  const { t } = useTranslation("threadShell");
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
        <LoadedPane
          key={attempt}
          pane={rightPanel}
          props={props}
          fallback={frame(<RightPanelArriving />)}
        />
      )}
    </PaneLoadBoundary>
  );
}

export function PreviewPanel(props: ComponentProps<typeof previewPanel.current>) {
  const { t } = useTranslation("threadShell");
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
        <LoadedPane
          key={attempt}
          pane={previewPanel}
          props={props}
          fallback={frame(<PageArriving />)}
        />
      )}
    </PaneLoadBoundary>
  );
}

/** The Browser tab (ADR-148): its code, page runtime and words load on first use. */
export function BrowserPane(props: ComponentProps<typeof browserPane.current>) {
  const { t } = useTranslation("threadShell");
  const frame = (body: ReactNode) => (
    <section className="flex min-h-0 flex-1 flex-col" aria-label={t("panel.browser")}>
      {body}
    </section>
  );
  return (
    <PaneLoadBoundary
      retry={browserPane.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <LoadedPane
          key={attempt}
          pane={browserPane}
          props={props}
          fallback={frame(<RightPanelArriving />)}
        />
      )}
    </PaneLoadBoundary>
  );
}

/** The Device tab arriving: its tool bar over a screen-shaped block. */
function DeviceArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState
      label={t("loading")}
      className="flex min-h-0 flex-1 flex-col"
      bodyClassName="flex min-h-0 flex-1 flex-col"
    >
      <div className="flex h-11 items-center px-3">
        <Skeleton width={120} height={12} />
      </div>
      <div className="flex flex-1 items-center justify-center p-4">
        <Skeleton shape="block" width={200} height={400} style={{ borderRadius: 12 }} />
      </div>
    </LoadingState>
  );
}

/**
 * The Device tab (ADR-153): its code and its strings load when the tab
 * first opens, and a failed load stays inside the tab.
 */
export function DevicePanel(props: ComponentProps<typeof devicePanel.current>) {
  return (
    <PaneLoadBoundary
      retry={devicePanel.retry}
      failed={(retry, retrying) => <LoadFailed retry={retry} retrying={retrying} />}
    >
      {(attempt) => (
        <LoadedPane key={attempt} pane={devicePanel} props={props} fallback={<DeviceArriving />} />
      )}
    </PaneLoadBoundary>
  );
}

/** A dialog's form arriving: a field and a line of help. */
export function DialogArriving() {
  const { t } = useTranslation("common");
  return (
    <LoadingState label={t("loading")} bodyClassName="flex flex-col gap-3">
      <Skeleton shape="block" width="100%" height={36} />
      <Skeleton width="60%" height={10} />
    </LoadingState>
  );
}
