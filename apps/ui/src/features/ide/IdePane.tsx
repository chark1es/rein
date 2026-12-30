import "@/styles/panels.css";
import "@/styles/viewParts.css";

import {
  CheckIcon,
  Code2Icon,
  FileCodeIcon,
  GitBranchIcon,
  HandIcon,
  SearchIcon,
  TriangleAlertIcon,
  WifiOffIcon,
  XIcon,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { type ChipOption, ChipSelect } from "@/components/common/ChipSelect";
import { EmptyState } from "@/components/common/EmptyState";
import { SwapLabel } from "@/components/common/SwapLabel";
import { SidebarReveal } from "@/components/shell/Sidebar";
import { ViewCluster } from "@/components/thread/ThreadHeader";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { MOD, SHIFT } from "@/components/ui/kbd";
import { selectTriggerVariants } from "@/components/ui/select";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { Tip } from "@/components/ui/tooltip";
import { TerminalPanel } from "@/features/terminal/TerminalPanel";
import type { FsDiff, FsDiffCommit, ThreadSummary } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useRootFlag } from "@/hooks/use-root-flag";
import { glyphForAgentState, glyphForThread } from "@/lib/agentGlyph";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { drafts, readThreadDraft, writeDraftFromOutside } from "@/lib/drafts";
import { machineSeed } from "@/lib/entities";
import { monogram } from "@/lib/grouping";
import { formatNumber, i18n } from "@/lib/i18n";
import { fixedThreadPlace } from "@/lib/keptHost";
import { goUp } from "@/lib/platform/goBack";
import { isImeKey, isTouchPrimary } from "@/lib/softwareKeyboard";
import {
  ensureThread,
  openNewThread,
  pushToast,
  setIdeActivePath,
  setPanelTab,
  setView,
  takePendingIdePath,
  toggleTerminal,
  useApp,
} from "@/lib/store/appStore";
import { useWorkOwner } from "@/lib/store/cache/keptWork";
import type { MachineKey } from "@/lib/store/machines";
import { latestRealTurn } from "@/lib/store/projection";
import { activeThread } from "@/lib/thread-selection";
import { cn } from "@/lib/utils";
import { BranchPicker } from "./BranchPicker";
import { daemonPagesBranches } from "./branchPages";
import { CodeEditor, type CursorPosition, type EditorSnapshots } from "./CodeEditor";
import { DiffView } from "./DiffView";
import { computeDiff } from "./diff";
import { otherBranchOf } from "./keptEdits";
import { languageLabel } from "./language";
import {
  type ClaimedComments,
  claimReviewComments,
  commentsNow,
  deleteReviewComment,
  type ReviewComment,
  sendCommentsToDraft,
  useKeptReviewComments,
} from "./reviewComments";
import { SearchPanel } from "./SearchPanel";
import {
  baseOptions,
  commitLabel,
  DIFF_SOURCES,
  type DiffSource,
  diffSourceHint,
  diffSourceName,
} from "./sources";
import { TabStrip } from "./TabStrip";
import type { IdeTab } from "./tabs";
import { folderOwner, useIdeSession, type WorkspaceOption } from "./useIdeSession";

function workspaceName(path: string): string {
  return path.split("/").filter(Boolean).at(-1) ?? path;
}

function workspaceFor(
  thread: ThreadSummary | null,
  turnId: string | null,
  computer: MachineKey | null,
  owner: string,
): WorkspaceOption | null {
  if (!thread?.workspace_path) return null;
  return {
    computer,
    owner,
    path: thread.workspace_path,
    host: thread.host,
    branch: thread.branch ?? null,
    threadId: thread.thread_id,
    threadTitle: thread.title,
    turnId,
    harness: thread.harness,
    activity: thread.last_activity,
  };
}

/** A cursor position in the status bar, without grouping ("Ln 1204"). */
function position(value: number): string {
  return formatNumber(value, { useGrouping: false });
}

/**
 * The commit chip's options. A commit already chosen keeps its chip while the
 * list is out (a reload, a list that failed): it is named by its short sha
 * until the list names it properly.
 */
function commitOptions(
  commits: readonly FsDiffCommit[],
  chosen: string | null,
): ChipOption<string>[] {
  const options: ChipOption<string>[] = commits.map((commit) => ({
    value: commit.sha,
    label: commitLabel(commit),
    hint: `${commit.author} · ${commit.short_sha}`,
  }));
  if (chosen && !commits.some((commit) => commit.sha === chosen)) {
    options.unshift({ value: chosen, label: chosen.slice(0, 7) });
  }
  return options;
}

/**
 * A source chip whose options are still being read: the chip's own frame
 * with a bar where its label goes. The frame is there at once and only the
 * bar waits 180 ms, so the bar does not jump when the real chip replaces it.
 * No opacity on the frame: it would dim the bar below its contrast floor.
 */
function ChipSkeleton({ label }: { label: string }) {
  return (
    <span
      className={cn(selectTriggerVariants(), "pointer-events-none w-36")}
      data-slot="chip-skeleton"
    >
      <LoadingState inline label={label} className="min-w-0 flex-1">
        <Skeleton width="72%" height={8} />
      </LoadingState>
    </span>
  );
}

export function IdePane() {
  const { t } = useTranslation(["ide", "common"]);
  const isPhone = useIsPhone();
  const threads = useApp((state) => state.threads);
  const hosts = useApp((state) => state.hosts);
  const route = useApp((state) => state.ui.route);
  const selectedThread = useApp((state) => state.ui.selectedThreadId);
  const connection = useApp((state) => state.connection.status);
  const terminalOpen = useApp((state) => state.ui.layout.terminalOpen);
  const offline = connection !== "online";

  const thread = activeThread(threads, selectedThread);
  // Only the newest turn's id: a streamed token changes a log, not this, so
  // the IDE is not drawn again for it.
  const threadId = thread?.thread_id ?? null;
  const latestTurn = useApp((state) =>
    threadId ? (latestRealTurn(state.logs[threadId]?.turns)?.id ?? null) : null,
  );
  // An open thread is always the computer in front's.
  const computer = useApp((state) => state.focus);
  const owner = useApp(folderOwner);
  const workspace = useMemo(
    () => workspaceFor(thread, latestTurn, computer, owner),
    [thread, latestTurn, computer, owner],
  );
  const reviewComputer = useKeptReviewComments(computer, useWorkOwner(computer), threadId);

  const [panel, setPanel] = useState<"search" | "diff" | null>(null);
  const session = useIdeSession(workspace, panel === "diff");
  const active = session.active;
  const { state } = session;
  const pendingIdePath = useApp((store) => store.ui.pendingIdePath);
  const pendingIdeLine = useApp((store) => store.ui.pendingIdeLine ?? null);
  const openFile = session.openFile;
  const ideActivePath = active?.path ?? null;

  // Each open tab's editor state (its own undo history), kept here so it
  // survives the editor unmounting while another file loads. A path is only
  // unique inside one workspace.
  const editorSnapshots = useRef<EditorSnapshots>(new Map());
  const editorKeyPrefix = `${state.workspaceKey ?? ""}\u0000`;
  const openEditorKeys = state.tabs.tabs.map((tab) => `${editorKeyPrefix}${tab.path}`).join("\n");
  useEffect(() => {
    const open = new Set(openEditorKeys.split("\n"));
    for (const key of editorSnapshots.current.keys()) {
      if (!open.has(key)) editorSnapshots.current.delete(key);
    }
  }, [openEditorKeys]);

  // A file opened by Enter or a click is one the person wants to type in, once
  // its text is there. Not after they moved on meanwhile, and not where the
  // focus would raise an on-screen keyboard.
  const opened = useRef<{ path: string; from: Element | null } | null>(null);
  const [openNonce, setOpenNonce] = useState(0);
  const openForTyping = useCallback(
    (path: string, line: number | null = null) => {
      opened.current = isTouchPrimary() ? null : { path, from: document.activeElement };
      setOpenNonce((value) => value + 1);
      openFile(path, line);
    },
    [openFile],
  );
  const takesFocus = useCallback((path: string) => {
    const waiting = opened.current;
    if (!waiting || waiting.path !== path) return false;
    opened.current = null;
    const now = document.activeElement;
    return now === null || now === document.body || now === waiting.from;
  }, []);

  // A click in the panel's Files tab asks the IDE to open that file; the IDE
  // consumes the request here so the panel never needs the editor's state.
  // A file reference in an agent's message also names the line (ADR-128).
  // It waits until the workspace's own state is in place, which would
  // otherwise replace the tab it opens.
  const sessionReady = session.ready;
  useEffect(() => {
    if (!pendingIdePath || !sessionReady) return;
    const line = pendingIdeLine;
    const path = takePendingIdePath();
    if (path) openForTyping(path, line);
  }, [pendingIdePath, pendingIdeLine, openForTyping, sessionReady]);

  // The panel's tree highlights the file the editor is showing, and its question before a
  // revert names the files that neither the editor nor the diff has shown: one that is
  // still loading, or that could not be read or drawn, is not on screen.
  const { diff } = state;
  const hasDiff = diff && !state.diffLoading && !state.diffError && !diff.binary && !diff.too_large;
  const hasText = active && !active.loading && !active.error && !active.binary && !active.truncated;
  const onScreen = panel === "diff" ? (hasDiff ? diff.path : null) : hasText ? active.path : null;
  // Until another thread's folder is in place, what is drawn is still the last one's.
  const ideShownPath = sessionReady ? onScreen : null;
  const shownFolder = workspace?.path ?? null;
  useEffect(() => {
    const isWhole = ideShownPath !== null && threadId !== null && shownFolder !== null;
    setIdeActivePath(
      ideActivePath,
      isWhole ? { path: ideShownPath, threadId, workspace: shownFolder } : null,
    );
  }, [ideActivePath, ideShownPath, threadId, shownFolder]);

  useEffect(() => () => setIdeActivePath(null), []);

  // Closing the search panel stops its search on the daemon (ADR-209).
  const searchOpen = panel === "search";
  const { stopSearch } = session;
  useEffect(() => {
    if (!searchOpen) stopSearch();
  }, [searchOpen, stopSearch]);
  const [terminalMounted, setTerminalMounted] = useState(terminalOpen);
  // Anything that opens the terminal through the store (a project action's
  // "Show output", the shortcut) mounts the panel, not only the header button.
  useEffect(() => {
    if (terminalOpen) setTerminalMounted(true);
  }, [terminalOpen]);
  const [cursor, setCursor] = useState<CursorPosition>({ line: 1, column: 1 });
  const [pendingClose, setPendingClose] = useState<IdeTab | null>(null);
  const [closing, setClosing] = useState(false);
  const [resolving, setResolving] = useState<"mine" | "theirs" | null>(null);
  // The question names a tab of the workspace it was asked in.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the workspace is the trigger.
  useEffect(() => setPendingClose(null), [state.workspaceKey]);

  // The diff pane follows the editor tab in every mode. A file picked inside
  // the pane (the phone Turn picker, a Branch or Commits row) is the person's
  // choice and must stay until they pick another one or switch tabs; entries
  // in a wider review's file list remain one click away.
  const diffTabPath = active?.path ?? null;
  const followDiffTab = session.followDiffTab;
  const followedTabRef = useRef<string | null>(null);
  useEffect(() => {
    // While the next workspace is loading, the active tab still belongs to
    // the last one. Even identical relative paths name different files.
    if (!sessionReady || panel !== "diff" || !diffTabPath) {
      followedTabRef.current = null;
      return;
    }
    if (followedTabRef.current === diffTabPath) return;
    followedTabRef.current = diffTabPath;
    // Entering the pane (or switching the source) already asked for the tab's
    // file. `followDiffTab` itself skips a tab the pane is already showing,
    // and takes over a list load that would open another file.
    void followDiffTab(diffTabPath);
  }, [sessionReady, panel, diffTabPath, followDiffTab]);

  useEffect(() => {
    setCursor({ line: 1, column: 1 });
  }, []);

  // The IDE can be opened straight from a URL, before any thread screen has
  // hydrated the log that carries the latest turn id for agent diffs.
  useEffect(() => {
    if (thread?.thread_id) ensureThread(thread.thread_id);
  }, [thread?.thread_id]);

  const toastError = useCallback((error: unknown) => {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("ide:save.failed"),
      description: proto.message,
      variant: "error",
    });
  }, []);

  const save = useCallback(() => {
    if (!active) return;
    void session.saveTab(active.path).catch(toastError);
  }, [active, session.saveTab, toastError]);

  const close = useCallback(
    (path: string) => {
      const result = session.requestClose(path);
      if (result.dirty) setPendingClose(result.tab);
    },
    [session.requestClose],
  );

  const saveAndClose = useCallback(async () => {
    const tab = pendingClose;
    if (!tab) return;
    setClosing(true);
    try {
      // A refused save leaves the tab open and asks about the conflict instead.
      await session.saveAndCloseTab(tab.path);
      setPendingClose(null);
    } catch (error) {
      toastError(error);
    } finally {
      setClosing(false);
    }
  }, [pendingClose, session.saveAndCloseTab, toastError]);

  const openDiff = useCallback(
    (path: string, source: DiffSource) => {
      // Asking for this file directly is the follow this tab already had; the
      // tab-follow effect must not ask a second time. The guard compares tab
      // paths, so remember the tab's file, not the row that was opened.
      followedTabRef.current = diffTabPath;
      setPanel("diff");
      void session.openDiff(path, source);
    },
    [diffTabPath, session.openDiff],
  );

  const reloadFailed = useCallback((path: string, error: unknown) => {
    pushToast({
      title: i18n.t("ide:file.reloadFailed", { path }),
      description: errorWords(toProtoError(error)).message,
      variant: "error",
    });
  }, []);

  /** Reads a file again, and says so when newer text stopped that. */
  const reload = useCallback(
    async (path: string) => {
      try {
        if ((await session.reload(path)) === "reloaded") return;
        pushToast({
          title: i18n.t("ide:file.reloadKept", { path }),
          description: i18n.t("ide:file.reloadKeptBody"),
        });
      } catch (error) {
        reloadFailed(path, error);
      }
    },
    [reloadFailed, session.reload],
  );

  // Stable, so the search results beside the editor are not drawn again for
  // every letter typed in it.
  const openMatch = useCallback(
    (path: string, line: number) => {
      openForTyping(path, line);
      setPanel(null);
    },
    [openForTyping],
  );

  /** Undoes the change on screen, or says why not and shows the file as it is. */
  const revert = useCallback(
    async (diff: FsDiff) => {
      const { path } = diff;
      try {
        const end = await session.revertTo(diff);
        if (end !== "reverted") {
          pushToast({
            title: i18n.t(end === "unsaved" ? "ide:diff.revertUnsaved" : "ide:diff.revertChanged", {
              path,
            }),
            description: i18n.t(
              end === "unsaved" ? "ide:diff.revertUnsavedBody" : "ide:diff.revertChangedBody",
            ),
          });
          if (end === "unsaved") return;
        }
        void session.rereadDiff(diff);
      } catch (error) {
        pushToast({
          title: i18n.t("ide:diff.revertFailed", { path }),
          description: errorWords(toProtoError(error)).message,
          variant: "error",
        });
      }
    },
    [session.revertTo, session.rereadDiff],
  );

  /** Adds every pending comment to the thread's draft; sending stays manual. */
  const sendReviewComments = useCallback(
    (asked: ReviewComment[]) => {
      if (!workspace?.host || !workspace.threadId || asked.length === 0) return;
      // Whose draft it is, named before anything waits: by the time the comments
      // are claimed, another computer with such a thread can be in front.
      const [host, target] = fixedThreadPlace(workspace.host, workspace.threadId);
      const add = (comments: ReviewComment[]) => {
        if (comments.length === 0) return;
        sendCommentsToDraft({
          host,
          threadId: target,
          comments,
          read: readThreadDraft,
          write: writeDraftFromOutside,
          stored: (_host, _thread, revision) =>
            drafts.slots.kept({ scope: "thread", host, target }, revision),
          remove: deleteReviewComment,
        });
        pushToast({
          title: i18n.t("ide:comments.added", { count: comments.length }),
          description: i18n.t("ide:comments.addedBody"),
        });
      };
      const send = ({ mine, unsure, elsewhere, changed }: ClaimedComments) => {
        if (unsure.length > 0) {
          pushToast({
            variant: "error",
            title: i18n.t("ide:comments.notClaimed", { count: unsure.length }),
            description: i18n.t("ide:comments.notClaimedBody"),
            // Trying again is the same press. This is for a claim that never comes: storage
            // is full, or another window signed out, which ends this one's leave to it.
            action: {
              label: i18n.t("ide:comments.addAnyway"),
              onClick: () => add(commentsNow(unsure)),
            },
          });
        }
        if (changed > 0) {
          pushToast({
            title: i18n.t("ide:comments.changedElsewhere"),
            description: i18n.t("ide:comments.changedElsewhereBody"),
          });
        }
        if (elsewhere > 0 && mine.length === 0) {
          pushToast({
            title: i18n.t("ide:comments.sentElsewhere"),
            description: i18n.t("ide:comments.sentElsewhereBody"),
          });
        }
        add(mine);
      };
      const claimed = claimReviewComments(asked);
      if (claimed instanceof Promise) void claimed.then(send);
      else send(claimed);
    },
    [workspace],
  );

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      // The Escape that closes an input method's list does not close the pane.
      if (isImeKey(event)) return;
      const mod = event.metaKey || event.ctrlKey;
      if (mod && event.key.toLowerCase() === "s") {
        event.preventDefault();
        save();
        return;
      }
      // The terminal takes this chord for its own find while it has the focus.
      if (mod && event.shiftKey && event.key.toLowerCase() === "f" && !event.defaultPrevented) {
        event.preventDefault();
        setPanel((current) => (current === "search" ? null : "search"));
        return;
      }
      // The editor's find panel and an open menu take Escape first.
      if (event.key === "Escape" && !event.defaultPrevented && panel) setPanel(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [panel, save]);

  const [pathCopied, setPathCopied] = useState(false);
  const pathCopyTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (pathCopyTimer.current !== null) window.clearTimeout(pathCopyTimer.current);
    },
    [],
  );
  // The new-device card sits under the editor bar (`.q-ebar`): an attribute,
  // not a :has() over the pane that holds the stream (streamRestyle.sweep.test.ts).
  useRootFlag("ide-bar", !!workspace);

  if (!workspace) {
    return (
      <main className="q-main" aria-label={t("label")} style={{ flex: 1 }}>
        <EmptyState
          className="flex-1"
          icon={Code2Icon}
          title={t("noWorkspace.title")}
          description={t("noWorkspace.body")}
          action={
            <Button onClick={() => goUp({ kind: "inbox" })}>{t("noWorkspace.goToInbox")}</Button>
          }
        />
      </main>
    );
  }
  const external = active ? state.external[active.path] : undefined;
  const begunOn = active ? otherBranchOf(state.workspaceKey, active.path, workspace.branch) : null;
  const readOnly = offline || !active || active.binary || active.truncated;
  const editor = (() => {
    if (!active) {
      return (
        <EmptyState
          className="flex-1"
          icon={FileCodeIcon}
          title={t("noFile.title")}
          description={t("noFile.body")}
          action={
            <>
              <Button variant="secondary" onClick={() => setPanelTab("files")}>
                {t("noFile.showFiles")}
              </Button>
              <Button variant="ghost" onClick={() => setPanel("search")}>
                <SearchIcon aria-hidden />
                {t("search.run")}
              </Button>
            </>
          }
          shortcut={`${MOD} ${SHIFT} F`}
        />
      );
    }
    if (active.loading) {
      return (
        <LoadingState label={t("file.loading")} bodyClassName="grid gap-2 p-4">
          {[30, 43, 56, 69, 82, 45, 58, 71, 84, 37, 50, 63].map((width) => (
            <Skeleton key={width} height={11} width={`${width}%`} />
          ))}
        </LoadingState>
      );
    }
    if (active.error) {
      return (
        <div style={{ margin: 16, fontSize: 12, color: "var(--fg-2)" }}>
          <p
            style={{
              margin: 0,
              fontWeight: 500,
              color: "var(--fg)",
              display: "flex",
              alignItems: "center",
              gap: 6,
            }}
          >
            <TriangleAlertIcon
              className="q-icon s14"
              style={{ color: "var(--danger)" }}
              aria-hidden
            />
            {t("file.didNotOpen", { name: active.name })}
          </p>
          <p style={{ margin: "4px 0 0" }}>{active.error.message}</p>
          {active.error.hint ? (
            <p style={{ margin: "4px 0 0", color: "var(--fg-3)" }}>{active.error.hint}</p>
          ) : null}
          <button
            type="button"
            className="q-btn secondary"
            style={{ marginTop: 12, height: 26 }}
            onClick={() => void reload(active.path)}
          >
            {t("common:tryAgain")}
          </button>
        </div>
      );
    }
    if ((active.binary || active.truncated) && active.content.length === 0) {
      return (
        <div style={{ margin: 16, fontSize: 12, color: "var(--fg-2)" }}>
          <p
            style={{
              margin: 0,
              fontWeight: 500,
              color: "var(--fg)",
              display: "flex",
              alignItems: "center",
              gap: 6,
            }}
          >
            <TriangleAlertIcon
              className="q-icon s14"
              style={{ color: "var(--warn)" }}
              aria-hidden
            />
            {active.binary ? t("file.binary") : t("file.tooLarge")}
          </p>
          <p style={{ margin: "4px 0 0" }}>{active.hint ?? t("file.leftToTerminal")}</p>
          <div style={{ display: "flex", alignItems: "center", gap: 8, marginTop: 12 }}>
            <button
              type="button"
              className="q-btn secondary"
              style={{ height: 26 }}
              onClick={() => openDiff(active.path, "head")}
            >
              {t("file.viewDiff")}
            </button>
            <button
              type="button"
              className="q-btn ghost"
              style={{ height: 26 }}
              onClick={() => setPanelTab("files")}
            >
              {t("file.pickAnother")}
            </button>
          </div>
        </div>
      );
    }
    return (
      <CodeEditor
        path={active.path}
        documentKey={`${editorKeyPrefix}${active.path}`}
        snapshots={editorSnapshots.current}
        content={active.content}
        revision={active.diskRevision}
        readOnly={readOnly}
        revealLine={active.revealLine}
        revealNonce={active.revealNonce}
        openNonce={openNonce}
        takesFocus={takesFocus}
        onChange={(content) => session.setTabContent(active.path, content)}
        onSave={save}
        onCursor={setCursor}
      />
    );
  })();

  const showDiff = panel === "diff";
  const enterDiff = () => {
    // Entering the pane already asks for the tab's file; mark the tab as
    // handled so the follow effect does not ask twice.
    followedTabRef.current = active?.path ?? null;
    setPanel("diff");
    void session.selectDiffSource(state.diffSource);
  };
  const shownPath = showDiff
    ? (state.diffPath ?? active?.path ?? workspace.path)
    : (active?.path ?? workspace.path);
  const workspaceHostName = hosts[workspace.host]?.name ?? workspace.host;
  const copyShownPath = () => {
    if (!shownPath) return;
    void navigator.clipboard?.writeText(shownPath).then(() => {
      setPathCopied(true);
      if (pathCopyTimer.current !== null) window.clearTimeout(pathCopyTimer.current);
      pathCopyTimer.current = window.setTimeout(() => setPathCopied(false), 2000);
    });
  };
  const projectName = workspaceName(workspace.path);
  const glyph = thread
    ? glyphForThread(thread, hosts[thread.host]?.online ?? false)
    : glyphForAgentState("idle");

  const backToThread = () => {
    if (!thread) return;
    if (route.kind === "ide") goUp({ kind: "thread", threadId: thread.thread_id });
    else setView("thread");
  };

  return (
    <>
      <main className="q-main" aria-label={t("label")} style={{ flex: 1 }}>
        <header className="q-th-head bare">
          <SidebarReveal />
          <div className="q-th-titles">
            <h1 className="q-ws-title">
              <span className="q-pmono" aria-hidden="true">
                {monogram(projectName)}
              </span>
              {projectName}
            </h1>
            <div className="q-prov">
              <EntityAvatar
                seed={machineSeed(workspace.host)}
                kind="machine"
                label={workspaceHostName}
                size={14}
              />
              <span>{workspaceHostName}</span>
              <span className="q-sep">/</span>
              <span className="q-mono" style={{ fontSize: 12 }}>
                {workspace.path}
              </span>
            </div>
          </div>
          {thread ? (
            <Tip label={t("header.backToThread")} command="view.toggle">
              <button type="button" className="q-tchip" onClick={backToThread}>
                <AgentGlyph glyph={glyph} size={14} />
                <span className="t" dir="auto">
                  {thread.title}
                </span>
                {thread.needs_attention ? (
                  <span className="s">{t("header.needsApproval")}</span>
                ) : null}
              </button>
            </Tip>
          ) : null}
          <div className="q-th-actions">
            <span className="q-vsep" />
            <ViewCluster
              terminalOpen={terminalOpen}
              onToggleTerminal={() => {
                setTerminalMounted(true);
                toggleTerminal();
              }}
            />
          </div>
        </header>

        <TabStrip
          tabs={state.tabs.tabs}
          activePath={state.tabs.activePath}
          note={state.restoredTabs > 0 ? t("tabs.restored", { count: state.restoredTabs }) : null}
          onActivate={session.activateTab}
          onClose={close}
          onReorder={session.moveTab}
        />

        <div className="q-ebar">
          <Tip
            lazy
            label={
              // The path is cut in a narrow pane.
              <span className="grid gap-0.5">
                <span className="q-mono">{shownPath}</span>
                <span>{pathCopied ? t("common:copied") : t("workspace.copyPath")}</span>
              </span>
            }
          >
            <button
              type="button"
              className="q-mono -mx-1 inline-flex min-w-0 items-center gap-1.5 rounded-sm px-1 text-left transition-colors hover:bg-hover"
              // The bar names what the main area shows: the diff's file while the
              // diff is open (it can outlive its tab), the editor's file otherwise.
              style={{
                fontSize: 12,
                color: "var(--fg)",
              }}
              onClick={copyShownPath}
            >
              <span className="min-w-0 truncate">{shownPath}</span>
              {pathCopied ? (
                <CheckIcon
                  className="q-icon s12 shrink-0 text-muted-foreground"
                  strokeWidth={1.75}
                  aria-hidden
                />
              ) : null}
            </button>
          </Tip>
          <span className="grow" />
          <Tabs
            className="flex-row"
            value={showDiff ? "diff" : "edit"}
            onValueChange={(value) => {
              if (value === "edit") {
                setPanel((current) => (current === "diff" ? null : current));
              } else if (value === "diff") {
                enterDiff();
              }
            }}
          >
            <TabsList variant="segmented" aria-label={t("bar.mode")}>
              <TabsTab value="edit">{t("common:edit")}</TabsTab>
              <TabsTab
                value="diff"
                disabled={!active && !state.diffPath}
                onClick={() => {
                  if (showDiff) enterDiff();
                }}
              >
                {t("bar.diff")}
              </TabsTab>
            </TabsList>
          </Tabs>
          <ChipSelect<DiffSource>
            label={t("bar.source")}
            value={state.diffSource}
            options={DIFF_SOURCES.map((source) => ({
              value: source,
              label: diffSourceName(source),
              hint: diffSourceHint(source),
            }))}
            onChange={(value) => {
              followedTabRef.current = active?.path ?? null;
              setPanel("diff");
              void session.selectDiffSource(value);
            }}
          />
          {/* A placeholder only stands in for a chip with nothing to show yet: a
              base already chosen or a list already read stays, disabled while
              it refreshes. */}
          {showDiff &&
          state.diffSource === "branch" &&
          state.branchesLoading &&
          !(state.diffBase ?? state.diffFiles?.base) &&
          (state.diffBranches?.branches.length ?? 0) === 0 ? (
            <ChipSkeleton label={t("bar.loadingBranches")} />
          ) : showDiff && state.diffSource === "branch" && daemonPagesBranches() ? (
            <BranchPicker
              host={workspace.host}
              workspace={workspace.path}
              base={state.diffBase ?? state.diffFiles?.base ?? null}
              placeholder={t("bar.defaultBase")}
              onChange={(value) => void session.setDiffBase(value)}
            />
          ) : showDiff && state.diffSource === "branch" ? (
            <ChipSelect
              label={t("bar.baseBranch")}
              value={state.diffBase ?? state.diffFiles?.base ?? ""}
              placeholder={
                state.branchesError
                  ? t("bar.branchesUnavailable")
                  : state.diffFiles?.base
                    ? t("bar.vsBase", { base: state.diffFiles.base })
                    : t("bar.defaultBase")
              }
              options={baseOptions(
                state.diffBranches?.branches ?? [],
                state.diffBase ?? state.diffFiles?.base ?? null,
              ).map((option) => ({
                value: option.value,
                label: option.label,
                ...(option.current ? { hint: t("bar.currentBase") } : {}),
              }))}
              disabled={state.branchesLoading}
              onChange={(value) => void session.setDiffBase(value)}
            />
          ) : null}
          {showDiff &&
          state.diffSource === "commit" &&
          state.commitsLoading &&
          !state.diffCommit &&
          (state.diffCommits?.commits.length ?? 0) === 0 ? (
            <ChipSkeleton label={t("bar.loadingCommits")} />
          ) : showDiff && state.diffSource === "commit" ? (
            <ChipSelect
              label={t("bar.commit")}
              value={state.diffCommit ?? ""}
              placeholder={state.commitsError ? t("bar.commitsUnavailable") : t("bar.chooseCommit")}
              options={commitOptions(state.diffCommits?.commits ?? [], state.diffCommit)}
              disabled={state.commitsLoading || !state.diffCommits}
              onChange={(value) => void session.setDiffCommit(value)}
            />
          ) : null}
          {active ? (
            <Tip label={t("bar.handToAgentHint")}>
              <button
                type="button"
                className="q-btn ghost q-inline-end"
                style={{ height: 24 }}
                onClick={() => openNewThread()}
              >
                <HandIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("bar.handToAgent")}
              </button>
            </Tip>
          ) : null}
        </div>

        {begunOn !== null ? (
          <div
            role="status"
            className="flex flex-none items-center gap-2 border-b border-line bg-warn-soft px-4 py-1.5 text-xs text-warn"
          >
            <GitBranchIcon className="q-icon s14 shrink-0" strokeWidth={1.5} aria-hidden />
            <span className="min-w-0 break-words">
              {t("file.otherBranch", { from: begunOn, to: workspace.branch })}
            </span>
          </div>
        ) : null}

        {external && active ? (
          <div
            style={{
              display: "flex",
              flex: "none",
              alignItems: "center",
              gap: 8,
              padding: "5px 16px",
              borderBottom: "1px solid var(--line)",
              background: "var(--warn-soft)",
              color: "var(--warn)",
              fontSize: 12,
            }}
          >
            <TriangleAlertIcon className="q-icon s14" aria-hidden />
            <span style={{ minWidth: 0, flex: 1 }}>
              {external === "deleted" ? t("file.deletedOnDisk") : t("file.changedOnDisk")}
            </span>
            <button
              type="button"
              onClick={() => void reload(active.path)}
              className="q-btn ghost"
              style={{ height: 22 }}
            >
              {t("file.reload")}
            </button>
            <button
              type="button"
              onClick={() => session.keepMine(active.path)}
              className="q-btn ghost"
              style={{ height: 22 }}
            >
              {t("file.keepMine")}
            </button>
          </div>
        ) : null}

        <div style={{ position: "relative", display: "flex", minHeight: 0, flex: 1 }}>
          <div
            style={{ display: "flex", minWidth: 0, minHeight: 0, flex: 1, flexDirection: "column" }}
          >
            {showDiff ? (
              <DiffView
                path={state.diffPath ?? active?.path ?? null}
                source={state.diffSource}
                diff={state.diff}
                loading={state.diffLoading}
                error={state.diffError}
                changes={state.agentChanges}
                files={state.diffFiles}
                filesLoading={state.filesLoading}
                filesError={state.filesError}
                commits={state.diffCommits}
                host={workspace.host}
                harness={workspace.harness}
                threadId={workspace.threadId}
                computer={reviewComputer}
                scopeLabel={state.diff?.label ?? state.diffFiles?.label ?? null}
                changeTitle={workspace.threadTitle}
                changeAt={
                  workspace.threadId ? (threads[workspace.threadId]?.last_activity ?? null) : null
                }
                onSelectFile={(path) => void session.openDiff(path, state.diffSource)}
                onOpenFile={(path) => {
                  openForTyping(path);
                  setPanel(null);
                }}
                onRevert={(diff) => void revert(diff)}
                onSendComments={sendReviewComments}
                onCompareHead={() => void session.selectDiffSource("head")}
                onRefresh={() => void session.refreshDiffLists()}
              />
            ) : (
              <div
                className="q-code"
                style={{ display: "flex", flexDirection: "column", padding: 0 }}
              >
                {editor}
              </div>
            )}
          </div>

          {panel === "search" ? (
            <div
              style={
                isPhone
                  ? {
                      position: "absolute",
                      inset: 0,
                      zIndex: 20,
                      display: "flex",
                      flexDirection: "column",
                      background: "var(--bg)",
                    }
                  : {
                      width: 300,
                      flex: "none",
                      display: "flex",
                      flexDirection: "column",
                      borderLeft: "1px solid var(--line)",
                      minHeight: 0,
                    }
              }
            >
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  height: 40,
                  padding: "0 10px 0 14px",
                  borderBottom: "1px solid var(--line)",
                  flex: "none",
                }}
              >
                <span style={{ flex: 1, fontSize: 12, fontWeight: 600 }}>{t("search.title")}</span>
                <button
                  type="button"
                  onClick={() => setPanel(null)}
                  aria-label={t("search.close")}
                  className="q-ibtn"
                >
                  <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                </button>
              </div>
              <SearchPanel
                search={state.search}
                onQuery={session.setSearchQuery}
                onOption={session.setSearchOption}
                onRun={() =>
                  void session.runSearch({
                    query: state.search.query,
                    regex: state.search.regex,
                    caseSensitive: state.search.caseSensitive,
                    glob: state.search.glob,
                  })
                }
                onOpen={openMatch}
              />
            </div>
          ) : null}
        </div>

        {terminalMounted && workspace.threadId ? (
          <TerminalPanel
            key={workspace.threadId}
            threadId={workspace.threadId}
            host={workspace.host}
            cwd={workspace.path}
            hidden={!terminalOpen}
            onClose={toggleTerminal}
          />
        ) : null}

        <div className="q-statusbar">
          {thread?.branch ? (
            <span style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <GitBranchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {thread.branch}
            </span>
          ) : null}
          <span>{workspace.host ?? t("status.local")}</span>
          <span className="grow" />
          <span>
            {t("status.position", {
              line: position(cursor.line),
              column: position(cursor.column),
            })}
          </span>
          <span className={isPhone ? "hidden" : undefined}>
            {t("status.spaces", { size: formatNumber(2) })}
          </span>
          <span>{active?.encoding === "utf-8" ? "UTF-8" : (active?.encoding ?? "UTF-8")}</span>
          <span>{languageLabel(active?.path) ?? t("status.plainText")}</span>
          {offline ? (
            <span
              style={{ display: "flex", alignItems: "center", gap: 4, color: "var(--danger)" }}
              title={t("status.daemonOffline")}
            >
              <WifiOffIcon className="q-icon s14" aria-hidden />
              <span className={isPhone ? "hidden" : undefined}>{t("status.offline")}</span>
            </span>
          ) : null}
        </div>
      </main>

      <Dialog open={pendingClose !== null} onOpenChange={(open) => !open && setPendingClose(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("save.closeTitle", { name: pendingClose?.name ?? "" })}</DialogTitle>
            <DialogDescription>{t("save.closeBody")}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="ghost" onClick={() => setPendingClose(null)}>
              {t("common:cancel")}
            </Button>
            <Button
              variant="destructive"
              onClick={() => {
                if (pendingClose) session.confirmClose(pendingClose.path);
                setPendingClose(null);
              }}
            >
              {t("save.discard")}
            </Button>
            <Button onClick={() => void saveAndClose()} disabled={closing}>
              <SwapLabel labels={[t("save.saveAndClose"), t("common:saving")]} on={closing} />
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog
        open={state.conflict !== null}
        onOpenChange={(open) => !open && session.patch({ conflict: null })}
      >
        <DialogContent size="lg">
          <DialogHeader>
            <DialogTitle>
              {state.conflict?.deleted
                ? t("conflict.deletedTitle", { path: state.conflict.path })
                : t("conflict.changedTitle", { path: state.conflict?.path ?? "" })}
            </DialogTitle>
            <DialogDescription>
              {state.conflict?.deleted ? t("conflict.deletedBody") : t("conflict.changedBody")}
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            {state.conflict ? (
              <div className="max-h-64 overflow-auto rounded-lg border border-line bg-bg-side font-mono text-xs leading-4">
                {computeDiff(state.conflict.theirs, state.conflict.mine)
                  .slice(0, 80)
                  .map((line) => (
                    <div
                      key={`${line.kind}-${line.oldLine}-${line.newLine}`}
                      className={cn(
                        "flex gap-2 px-2",
                        line.kind === "added" && "bg-ok-soft text-ok",
                        line.kind === "removed" && "bg-danger-soft text-danger",
                      )}
                    >
                      <span className="w-4 shrink-0 text-fg-3">
                        {line.kind === "added" ? "+" : line.kind === "removed" ? "−" : " "}
                      </span>
                      <span className="whitespace-pre-wrap">{line.text || " "}</span>
                    </div>
                  ))}
              </div>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button variant="ghost" onClick={() => session.patch({ conflict: null })}>
              {t("common:cancel")}
            </Button>
            <Button
              variant="secondary"
              disabled={resolving !== null}
              onClick={() => {
                const path = state.conflict?.path ?? "";
                setResolving("theirs");
                void session
                  .resolveConflictTakeTheirs()
                  .catch((error) => reloadFailed(path, error))
                  .finally(() => setResolving(null));
              }}
            >
              <SwapLabel
                labels={[t("conflict.takeTheirs"), t("conflict.leaveDeleted")]}
                on={state.conflict?.deleted === true}
              />
            </Button>
            <Button
              disabled={resolving !== null}
              onClick={() => {
                setResolving("mine");
                void session
                  .resolveConflictKeepMine()
                  .catch(toastError)
                  .finally(() => setResolving(null));
              }}
            >
              <SwapLabel
                labels={[t("conflict.keepMine"), t("conflict.recreate"), t("common:saving")]}
                on={resolving === "mine" ? 2 : state.conflict?.deleted === true}
              />
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
