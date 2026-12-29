import {
  CheckIcon,
  CircleAlertIcon,
  CopyIcon,
  InboxIcon,
  RefreshCwIcon,
  ServerIcon,
  SquareIcon,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { SwapLabel } from "@/components/common/SwapLabel";
import { RegionBoundary } from "@/components/shell/ErrorBoundaries";
import { PhoneApprovalSheet, PhonePanelSheet, RewindDialog } from "@/components/shell/lazyDialogs";
import { TerminalPanel } from "@/components/shell/lazyPanes";
import { PhoneThreadBar } from "@/components/shell/PhoneBack";
import { useConnectionProblem } from "@/components/shell/useConnectionProblem";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
import { toastClearance } from "@/components/ui/sonner";
import { Tip } from "@/components/ui/tooltip";
import { ThreadFindBar } from "@/features/threadFind/ThreadFindBar";
import { ComputerMoveBanner } from "@/features/threads/ComputerMoveBanner";
import { moveBlockReason } from "@/features/threads/computerMove";
import { RestartContinueBar } from "@/features/threads/RestartContinueBar";
import { AutoResumeCards } from "@/features/usage/AutoResumeCard";
import { UsageFooter } from "@/features/usage/UsageFooter";
import { MissingWorktreeBar } from "@/features/worktrees/MissingWorktreeBar";
import { useIsPhone } from "@/hooks/use-media-query";
import { canStopTurn, glyphForAgentState } from "@/lib/agent";
import { problemNeedsPerson } from "@/lib/client/connectionStatus";
import { harnessLabel } from "@/lib/entities";
import { useFormat } from "@/lib/format";
import { isUnread, isWorking } from "@/lib/inbox";
import { onPhonePanel } from "@/lib/phonePanels";
import { goUp } from "@/lib/platform/goBack";
import {
  ensureThread,
  interruptThread,
  navigate,
  PREVIEW_EVENT,
  requestComposerFocus,
  retryThread,
  rewindRefusal,
  setPanelTab,
  toggleTerminal,
  useApp,
} from "@/lib/store/appStore";
import type { ApprovalItem, MessageItem, ThreadLog } from "@/lib/store/projection";
import { cn } from "@/lib/utils";
import { ApprovalCard } from "./ApprovalCard";
import { Composer } from "./Composer";
import { GuestRequestCard } from "./GuestRequestCard";
import { ThreadCite } from "./MessageActions";
import { PhoneApprovalSummary } from "./PhoneApprovalSummary";
import { PlainApprovalAnswer } from "./PlainApprovalAnswer";
import { ThreadContextBar } from "./ThreadContextBar";
import { ThreadHeader } from "./ThreadHeader";
import { ThreadLoadingSkeleton, ThreadLoadingStream, useThreadLoadClock } from "./ThreadSkeletons";
import { ThreadStream } from "./ThreadStream";
import { VisitWhileViewed } from "./VisitWhileViewed";

function WaitingForTurn({
  threadId,
  host,
  harness,
}: {
  threadId: string;
  host: string;
  harness: string;
}) {
  "use memo";
  const { t } = useTranslation(["thread", "common"]);
  const glyph = glyphForAgentState("thinking");
  return (
    <div className="q-stream">
      <div className="q-col">
        <div className="flex items-center gap-2">
          <AgentGlyph glyph={glyph} size={14} />
          <p className="q-faint" style={{ margin: 0, fontSize: 12 }}>
            {t("pane.waitingFor", { harness, host })}
          </p>
          <button
            type="button"
            className="q-btn ghost"
            style={{ height: 24, marginLeft: "auto" }}
            onClick={() => void interruptThread(threadId)}
          >
            {t("common:cancel")}
          </button>
        </div>
        <div className="mt-4 grid gap-2" aria-hidden>
          <div className="q-skel" style={{ height: 10, width: "82%" }} />
          <div className="q-skel" style={{ height: 10, width: "64%" }} />
          <div className="q-skel" style={{ height: 10, width: "44%" }} />
        </div>
        <p className="q-faint" style={{ marginTop: 16, fontSize: 12 }}>
          {t("pane.waitingNote")}
        </p>
      </div>
    </div>
  );
}

/** The approvals of a thread that still need an answer, oldest first. */
function pendingApprovalsOf(log: ThreadLog | undefined): ApprovalItem[] {
  return (log?.turns ?? [])
    .flatMap((turn) => turn.items)
    .filter((item): item is ApprovalItem => item.kind === "approval")
    .filter((item) => (log?.approvals?.[item.approvalId]?.status ?? "pending") !== "resolved");
}

/**
 * Says a running thread's computer can't be reached. A link rein is still
 * bringing back is the shell's to say (its toast or banner), and the running
 * turn reads "Stream paused": no banner here too. Its own component, so the
 * pane is not drawn again for every change to the connection.
 */
function UnreachableBanner({ host, seenAt }: { host: string; seenAt: string }) {
  "use memo";
  const { t } = useTranslation("thread");
  const connection = useApp((state) => state.connection.status);
  const { problem } = useConnectionProblem({ effects: false });
  // Online, it is the computer that is offline.
  const unreachable =
    connection === "online" ||
    connection === "offline" ||
    (problem !== null && problemNeedsPerson(problem));
  if (!unreachable) return null;
  return (
    <div className="q-banner wrap q-dock-notice" role="status">
      <span className="ic">
        <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        <b>{t("pane.unreachable", { host })}</b> {t("pane.readingAsOf", { time: seenAt })}
      </span>
    </div>
  );
}

export function ThreadPane({ threadId }: { threadId: string }) {
  "use memo";
  const format = useFormat();
  const { t } = useTranslation(["thread", "common"]);
  const summary = useApp((state) => state.threads[threadId]);
  const host = useApp((state) => state.hosts[summary?.host ?? ""]);
  const log = useApp((state) => state.logs[threadId]);
  const queued = useApp((state) => state.queues[threadId]?.queued);
  const threadError = useApp((state) => state.threadErrors[threadId]);
  const connection = useApp((state) => state.connection.status);
  const lastSyncAt = useApp((state) => state.lastSyncAt);
  const terminalOpen = useApp((state) => state.ui.layout.terminalOpen);
  const isPhone = useIsPhone();
  // Mount on first open, then keep the panel (and its PTYs) alive while hidden.
  const [terminalMounted, setTerminalMounted] = useState(terminalOpen);
  const [phonePanel, setPhonePanel] = useState<"changes" | "subagents" | "preview" | null>(null);
  /** The approval the phone's sheet was opened for: it never turns into the next one. */
  const [reviewing, setReviewing] = useState<string | null>(null);
  const [rewindTarget, setRewindTarget] = useState<{ threadId: string; itemId: string } | null>(
    null,
  );
  const [diagnosticsCopied, setDiagnosticsCopied] = useState(false);
  const diagnosticsTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (diagnosticsTimer.current !== null) window.clearTimeout(diagnosticsTimer.current);
    },
    [],
  );
  // Stable, so a memoised turn row is not drawn again for a new callback.
  const editFromHere = useCallback(
    (item: MessageItem) => setRewindTarget({ threadId, itemId: item.itemId }),
    [threadId],
  );
  // The pane's root, for find in thread and "Quote in composer" (ADR-110).
  const [mainEl, setMainEl] = useState<HTMLElement | null>(null);
  // The shortcut and the palette open the terminal through the store, not
  // the header button, so mount on any open.
  useEffect(() => {
    if (terminalOpen) setTerminalMounted(true);
  }, [terminalOpen]);

  useEffect(() => {
    ensureThread(threadId);
    setReviewing(null);
    setRewindTarget(null);
    setDiagnosticsCopied(false);
  }, [threadId]);

  // While the thread is open it stays seen, as in T3: a turn that finishes
  // under the person's eyes, or a thread reached by a link or a reload, is
  // recorded as visited instead of reading Unread in the list, while its
  // window is shown and focused (`VisitWhileViewed`).
  const unread = summary ? isUnread(summary) : false;

  // The delegated row in the stream opens the right panel's Subagents tab on
  // desktop, or the sheet's Subagents segment on a phone.
  useEffect(() => {
    const handler = () => {
      if (isPhone) setPhonePanel("subagents");
      else setPanelTab("subagents");
    };
    window.addEventListener("rein:subagents", handler);
    return () => window.removeEventListener("rein:subagents", handler);
  }, [isPhone]);

  // An HTML link in the stream opens the preview; a phone shows it in the
  // panel sheet, a desktop has already opened the right panel's tab.
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ threadId?: string }>).detail;
      if (detail?.threadId && detail.threadId !== threadId) return;
      if (isPhone) setPhonePanel("preview");
    };
    window.addEventListener(PREVIEW_EVENT, handler);
    return () => window.removeEventListener(PREVIEW_EVENT, handler);
  }, [isPhone, threadId]);

  // The composer's `/` menu asks for the phone sheet by event: it does not own
  // the sheet's state, and on a phone the desktop panel tab would go nowhere.
  useEffect(() => {
    if (!isPhone) return;
    return onPhonePanel(setPhonePanel);
  }, [isPhone]);

  // The stream's change-set card opens one turn in the Changes tab.
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ tab?: string }>).detail;
      if (isPhone) setPhonePanel(detail?.tab === "subagents" ? "subagents" : "changes");
      else setPanelTab(detail?.tab === "subagents" ? "subagents" : "changes");
    };
    window.addEventListener("rein:open-panel", handler);
    return () => window.removeEventListener("rein:open-panel", handler);
  }, [isPhone]);

  const pendingApprovals = pendingApprovalsOf(log);
  const firstApproval = pendingApprovals[0];
  const review = () => setReviewing(firstApproval?.approvalId ?? null);
  const reviewed = pendingApprovals.find((approval) => approval.approvalId === reviewing);
  const closeReview = () => setReviewing((now) => (now === reviewed?.approvalId ? null : now));
  // What a header, a sheet or a dialog holds open belongs to the thread it was
  // opened on: the next thread starts with none of it.
  const paneKey = `${summary?.host ?? ""}/${threadId}`;

  // The phone's panel sheet sits beside the pane. Every state below returns
  // the same shape (the pane, then the sheet or nothing), so the pane's
  // <main> is never remounted as a thread goes from loading to loaded: the
  // header stays where it is while the stream fills in.
  const sheet =
    isPhone && phonePanel && summary ? (
      // A sheet that fails to draw closes; the conversation stays.
      <RegionBoundary
        region="phone-sheet"
        resetKey={phonePanel}
        fallback="hidden"
        onFail={() => setPhonePanel(null)}
      >
        <PhonePanelSheet
          key={paneKey}
          thread={summary}
          initialTab={phonePanel}
          onClose={() => setPhonePanel(null)}
          onReview={review}
        />
      </RegionBoundary>
    ) : null;

  const loaded = log?.loaded ?? false;
  const loadClock = useThreadLoadClock();
  useEffect(() => {
    if (loaded || threadError) loadClock?.clear(threadId);
  }, [loadClock, threadId, loaded, threadError]);

  if (!summary && !log && !threadError) {
    return (
      <>
        {/* Not `aria-busy` itself: the stream's hidden status sits inside it. */}
        <main className="q-main" aria-label={t("pane.loading")}>
          <PhoneThreadBar />
          <ThreadLoadingSkeleton key={threadId} threadId={threadId} />
        </main>
        {sheet}
      </>
    );
  }

  if (!summary) {
    return (
      <>
        <main className="q-main" aria-label={t("header.thread")}>
          <PhoneThreadBar />
          <div className="q-center-empty">
            <div className="q-empty w-fit max-w-115" style={{ padding: 0 }}>
              <span className="q-danger">
                <CircleAlertIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
              </span>
              <h3 style={{ fontSize: 16, lineHeight: "24px", marginTop: 10 }}>
                {t("pane.loadFailed")}
              </h3>
              <p className="m-0">
                {threadError
                  ? t("pane.stillActive", { message: threadError.message })
                  : t("pane.notFound")}
              </p>
              <div className="flex gap-2">
                <button
                  type="button"
                  className="q-btn primary"
                  onClick={() => retryThread(threadId)}
                >
                  <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  {t("common:retry")}
                </button>
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() => navigate({ kind: "hosts" })}
                >
                  <ServerIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  {t("pane.openHost")}
                </button>
              </div>
            </div>
          </div>
        </main>
        {sheet}
      </>
    );
  }

  const hostOnline = host?.online ?? false;
  const stale = connection === "offline" || connection === "degraded";
  const offline = stale || !hostOnline;
  // On a phone the connection icon already explains a dropped link and
  // offers recovery. Keep the cached stream clear while it reconnects.
  const showThreadWarning = !isPhone || connection === "online";
  const seenAt =
    lastSyncAt !== null
      ? format.time(new Date(lastSyncAt).toISOString())
      : format.time(host?.last_seen ?? summary.last_activity);
  const turns = log?.turns ?? [];
  const pending = log?.pending ?? [];
  // A log read from its newest turns with none left to show (a rewind
  // removed them) still has older turns: the stream offers them (ADR-229).
  const partial = log?.earlier !== undefined;
  const waiting =
    loaded &&
    !partial &&
    turns.length === 0 &&
    pending.length === 0 &&
    summary.queued_count === 0 &&
    summary.agent_state !== "done";
  const hostName = host?.name ?? summary.host;
  const moveReason = moveBlockReason(summary.computer_move);
  const rewindBlocked = moveReason ?? rewindRefusal(summary, log, queued);
  const composer = (
    <>
      {summary.computer_move ? (
        <ComputerMoveBanner key={paneKey} id={threadId} move={summary.computer_move} />
      ) : null}
      {!moveReason ? (
        <>
          <MissingWorktreeBar summary={summary} readStatus={isPhone} />
          <Composer summary={summary} />
        </>
      ) : null}
    </>
  );

  /**
   * What is wrong with the view arrives by itself, so it sits over the
   * composer: a reader at the end follows it, and one reading back sees
   * nothing move (ADR-299).
   */
  const warnings =
    loaded && showThreadWarning ? (
      <>
        {(connection !== "online" || !hostOnline) && isWorking(summary) ? (
          <UnreachableBanner host={hostName} seenAt={seenAt} />
        ) : null}
        {threadError ? (
          <div className="q-banner err q-dock-notice" role="status">
            <span className="ic">
              <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </span>
            <span className="grow">
              <b>{t("pane.stale")}</b> {threadError.message}
            </span>
            <button
              type="button"
              className="q-btn ghost"
              style={{ height: 24 }}
              onClick={() => retryThread(threadId)}
            >
              {t("common:retry")}
            </button>
          </div>
        ) : null}
      </>
    ) : null;

  const main = (
    <main
      ref={setMainEl}
      className={cn(
        "q-main q-docked",
        terminalOpen && "q-term-open",
        isPhone && terminalOpen && "q-phone-term",
      )}
      aria-label={summary.title}
    >
      <ThreadHeader
        // Prefixed: siblings are keyed by the thread too.
        key={`header:${paneKey}`}
        summary={summary}
        host={host}
        onBack={() => goUp({ kind: "inbox" })}
        terminalOpen={terminalOpen}
        onToggleTerminal={toggleTerminal}
        onOpenPanel={() => setPhonePanel("changes")}
        stale={stale}
      />

      {loaded ? <ThreadFindBar threadId={threadId} turns={turns} root={mainEl} /> : null}
      <ThreadCite threadId={threadId} container={mainEl} />

      {!loaded && threadError && !log?.loading ? (
        <div className="q-center-empty">
          <div className="q-empty w-fit max-w-115" style={{ padding: 0 }}>
            <span className="q-danger">
              <CircleAlertIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
            </span>
            <h3 style={{ fontSize: 16, lineHeight: "24px", marginTop: 10 }}>
              {t("pane.loadFailed")}
            </h3>
            <p className="m-0">
              {threadError.message} {threadError.hint ?? t("pane.nothingLost")}
            </p>
            <div className="flex gap-2">
              <button type="button" className="q-btn primary" onClick={() => retryThread(threadId)}>
                <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("common:retry")}
              </button>
              {/* No composer is drawn here, so its Stop is not either. */}
              {canStopTurn(summary, { stale, hostOnline }) ? (
                <Tip label={t("header.stop")} command="turn.interrupt">
                  <button
                    type="button"
                    className="q-btn secondary"
                    onClick={() => void interruptThread(threadId)}
                  >
                    <SquareIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                    {t("header.stop")}
                  </button>
                </Tip>
              ) : null}
              <button
                type="button"
                className="q-btn secondary"
                onClick={() => navigate({ kind: "hosts" })}
              >
                <ServerIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("pane.openHost")}
              </button>
            </div>
            <Collapsible className="self-stretch text-xs text-muted-foreground">
              <CollapsibleTrigger className="text-xs">{t("pane.details")}</CollapsibleTrigger>
              <CollapsiblePanel>
                <dl className="q-kv" style={{ marginTop: 10, textAlign: "left" }}>
                  <dt>{t("pane.host")}</dt>
                  <dd>{hostName}</dd>
                  <dt>{t("pane.lastSeen")}</dt>
                  <dd className="q-num">{format.time(host?.last_seen ?? summary.last_activity)}</dd>
                  <dt>{t("pane.status")}</dt>
                  <dd>{threadError.code.replace(/_/g, " ")}</dd>
                  <dt>{t("pane.lastEvent")}</dt>
                  <dd className="q-num">{format.time(summary.last_activity)}</dd>
                </dl>
                <button
                  type="button"
                  className="q-btn ghost"
                  style={{ marginTop: 8, marginLeft: -10 }}
                  onClick={() => {
                    void navigator.clipboard
                      ?.writeText(
                        [
                          `thread: ${threadId}`,
                          `host: ${hostName}`,
                          `status: ${threadError.code}`,
                          `message: ${threadError.message}`,
                        ].join("\n"),
                      )
                      .then(() => {
                        setDiagnosticsCopied(true);
                        if (diagnosticsTimer.current !== null) {
                          window.clearTimeout(diagnosticsTimer.current);
                        }
                        diagnosticsTimer.current = window.setTimeout(
                          () => setDiagnosticsCopied(false),
                          2000,
                        );
                      });
                  }}
                >
                  {diagnosticsCopied ? (
                    <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  ) : (
                    <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  )}
                  <SwapLabel
                    labels={[t("pane.copyDiagnostics"), t("common:copied")]}
                    on={diagnosticsCopied}
                  />
                </button>
              </CollapsiblePanel>
            </Collapsible>
          </div>
        </div>
      ) : !loaded ? (
        <ThreadLoadingStream key={threadId} threadId={threadId} />
      ) : waiting ? (
        <WaitingForTurn
          threadId={threadId}
          host={host?.name ?? summary.host}
          harness={harnessLabel(summary.harness)}
        />
      ) : turns.length === 0 && summary.queued_count === 0 && !partial ? (
        <div className="q-center-empty">
          <div className="q-empty w-fit max-w-115" style={{ padding: 0 }}>
            <InboxIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
            <h3 style={{ fontSize: 16, lineHeight: "24px" }}>{t("pane.emptyTitle")}</h3>
            <p className="m-0">
              {summary.agent_state === "done"
                ? t("pane.emptyFinished", { host: host?.name ?? summary.host })
                : t("pane.emptyIdle", { host: host?.name ?? summary.host })}
            </p>
          </div>
        </div>
      ) : (
        <ThreadStream
          // One stream per thread: its scroll place and "at the end" state
          // never carry into another thread (ADR-114). Prefixed: the terminal
          // beside it is keyed by the same id.
          key={`stream:${threadId}`}
          threadId={threadId}
          summary={summary}
          turns={turns}
          pending={pending}
          // A stopped or failed turn has no single prompt to repeat safely: a
          // queued follow-up would be sent twice. Put the cursor back in the
          // composer instead.
          onReply={requestComposerFocus}
          onEditFromHere={editFromHere}
          editDisabledReason={rewindBlocked}
          staleAt={offline ? lastSyncAt : null}
        />
      )}

      {!threadError || loaded ? (
        <div ref={toastClearance} className="q-dock">
          <div className="q-col">
            {isPhone ? (
              <>
                <div className="q-dock-above">
                  {warnings}
                  <AutoResumeCards threadId={threadId} compact />
                  <RestartContinueBar summary={summary} />
                  {firstApproval ? (
                    <PhoneApprovalSummary
                      thread={summary}
                      hostName={hostName}
                      approval={firstApproval}
                      unclear={log?.approvals?.[firstApproval.approvalId]?.status === "unclear"}
                      onReview={review}
                    />
                  ) : null}
                  <GuestRequestCard threadId={threadId} />
                </div>
                {composer}
                <UsageFooter threadId={threadId} />
              </>
            ) : (
              <>
                <div className="q-dock-above">
                  {warnings}
                  <AutoResumeCards threadId={threadId} />
                  <RestartContinueBar summary={summary} />
                  <GuestRequestCard threadId={threadId} />
                  <ApprovalCard threadId={threadId} />
                </div>
                {composer}
                {/* One row: where it runs, the stats and the branch. */}
                {!moveReason ? <ThreadContextBar summary={summary} host={host} /> : null}
              </>
            )}
          </div>
        </div>
      ) : null}

      {terminalMounted ? (
        <TerminalPanel
          key={threadId}
          threadId={threadId}
          host={summary.host}
          cwd={summary.workspace_path}
          hidden={!terminalOpen}
          onClose={toggleTerminal}
        />
      ) : null}

      <RewindDialog
        key={`rewind:${paneKey}`}
        thread={summary}
        log={log}
        queued={queued}
        itemId={rewindTarget?.threadId === threadId ? rewindTarget.itemId : null}
        open={rewindTarget?.threadId === threadId}
        onOpenChange={(open) => {
          // A rewind of the thread before may end while this one's is open.
          if (!open) setRewindTarget((now) => (now?.threadId === threadId ? null : now));
        }}
      />

      {isPhone && reviewed ? (
        <PhoneApprovalSheet
          key={reviewed.approvalId}
          thread={summary}
          hostName={hostName}
          approval={reviewed}
          onClose={closeReview}
          fallbackBody={(retry) => (
            <PlainApprovalAnswer
              thread={summary}
              approval={reviewed}
              retry={retry}
              onDone={closeReview}
            />
          )}
        />
      ) : null}
    </main>
  );

  return (
    <>
      <VisitWhileViewed threadId={threadId} unread={unread} />
      {main}
      {sheet}
    </>
  );
}
