import "@/styles/panels.css";
import "@/styles/viewParts.css";

import {
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CircleSlashIcon,
  CircleXIcon,
  FileIcon,
  PlusIcon,
} from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { DevicePanel } from "@/components/shell/lazyPanes";
import {
  Menu,
  MenuContent,
  MenuGroupLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
} from "@/components/ui/menu";
import { Sheet, SheetClose, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsCount, TabsList, TabsTab } from "@/components/ui/tabs";
import { useDevicesEnabled, useFrontClient } from "@/features/devices/devicesStore";
import { PreviewPanel } from "@/features/preview/PreviewPanel";
import { DelegateDialog } from "@/features/subagents/DelegateDialog";
import { landingOf, MovedSubagent } from "@/features/subagents/MovedSubagent";
import { NativeTranscript } from "@/features/subagents/NativeTranscript";
import {
  openSubagentThread,
  readingThreadId,
  subagentComputer,
  subagentMachine,
  unreachableLabel,
} from "@/features/subagents/remoteSubagents";
import { FollowUp } from "@/features/subagents/SubagentsPanel";
import {
  cancelSubagent,
  stopNativeSubagent,
  stopNestedSubagent,
} from "@/features/subagents/subagentActions";
import {
  elapsedLabel,
  type SubagentRow as Row,
  rowFromView,
  rowStatusLabel,
  subagentTitle,
} from "@/features/subagents/subagentRows";
import {
  clearSubagentFocus,
  loadSubagents,
  openDelegate,
  useNow,
  useSubagentCount,
  useSubagentRows,
  useSubagentStore,
} from "@/features/subagents/subagentStore";
import type { SubagentView, ThreadSummary } from "@/gen";
import { glyphForAgentState } from "@/lib/agentGlyph";
import {
  harnessLabel,
  harnessSeed,
  machineSeed,
  subagentSeed,
  threadHarnessLabel,
} from "@/lib/entities";
import { absoluteTime, formatTokens } from "@/lib/format";
import { formatNumber, i18n } from "@/lib/i18n";
import { setPanelTab, useApp } from "@/lib/store/appStore";
import { FileDiff } from "./FileDiff";
import { usePanelChanges } from "./usePanelChanges";

function splitPath(path: string): { directory: string; name: string } {
  const index = path.lastIndexOf("/");
  return index < 0
    ? { directory: "", name: path }
    : { directory: path.slice(0, index + 1), name: path.slice(index + 1) };
}

/** A flat subagent row: phones do not have room for the desktop tree. */
function SubagentRow({
  glyph,
  title,
  byline,
  status,
  tone,
  muted = false,
  child = false,
  selected = false,
  children,
}: {
  glyph: ReactNode;
  title: string;
  byline: ReactNode;
  status: ReactNode;
  tone?: "accent" | "danger" | undefined;
  muted?: boolean;
  child?: boolean;
  selected?: boolean;
  children?: ReactNode;
}) {
  return (
    <div className={`q-ph-li q-ph-node${child ? " kid" : ""}${selected ? " sel" : ""}`}>
      <span className="q-ph-node-gl">{glyph}</span>
      <div className="grow">
        <div className="q-ph-node-t" style={muted ? { color: "var(--fg-2)" } : undefined}>
          {title}
        </div>
        <div className="s" style={{ display: "flex", alignItems: "center", gap: 5 }}>
          {byline}
        </div>
        <div
          className="s"
          style={
            tone
              ? { color: tone === "accent" ? "var(--accent-tx)" : "var(--danger)", fontWeight: 500 }
              : undefined
          }
        >
          {status}
        </div>
        {children}
      </div>
    </div>
  );
}

function phoneState(view: SubagentView): string {
  if (view.state === "awaiting_approval") {
    return view.budget.max_turns
      ? i18n.t("thread:subagents.phone.needsApprovalTurn", {
          turn: view.progress.turns_started + 1,
          cap: view.budget.max_turns,
        })
      : i18n.t("threadShell:subagents.state.awaiting_approval");
  }
  if (view.state === "failed" || view.state === "budget_exceeded") {
    return view.result?.error ?? i18n.t(`threadShell:subagents.state.${view.state}`);
  }
  const tokens = formatTokens(view.progress.tokens);
  if (view.state === "completed") return i18n.t("thread:subagents.phone.doneTokens", { tokens });
  if (view.state === "cancelled") return i18n.t("threadShell:subagents.state.cancelled");
  if (view.state === "starting") return i18n.t("threadShell:subagents.state.starting");
  return i18n.t("thread:subagents.phone.runningTokens", { tokens });
}

function PhoneSubagent({
  view,
  via,
  parentThreadId,
  onReview,
}: {
  view: SubagentView;
  /** The child on another computer this one is nested in (ADR-157). */
  via?: SubagentView;
  parentThreadId: string;
  onReview: () => void;
}) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const hosts = useApp((state) => state.hosts);
  const machine = subagentMachine(view, via);
  const computer = subagentComputer(machine, hosts);
  const hostName = computer.name;
  const unreachable = unreachableLabel(machine);
  const waiting = view.state === "awaiting_approval";
  const failed = view.state === "failed" || view.state === "budget_exceeded";
  const ended = failed || view.state === "completed" || view.state === "cancelled";
  const cancelling = useSubagentStore((state) => state.cancelling);
  const stopKey = via ? `sa:${view.subagent_id}` : view.subagent_id;
  return (
    <SubagentRow
      child
      selected={waiting}
      glyph={
        failed ? (
          <CircleXIcon className="q-icon q-danger" strokeWidth={1.5} aria-hidden />
        ) : view.state === "completed" ? (
          <CheckIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        ) : (
          <AgentGlyph glyph={glyphForAgentState(view.agent_state)} size={14} />
        )
      }
      title={subagentTitle(view)}
      byline={
        <>
          <EntityAvatar
            seed={subagentSeed(view.host, parentThreadId, view.subagent_id)}
            kind="subagent"
            label={t("subagents.avatar")}
            size={14}
          />
          <EntityAvatar seed={computer.seed} kind="machine" label={hostName} size={14} />
          {hostName} · {threadHarnessLabel(view.harness, view.launch?.agent_id)}
        </>
      }
      status={unreachable ? `${unreachable} · ${phoneState(view)}` : phoneState(view)}
      tone={waiting ? "accent" : failed ? "danger" : undefined}
    >
      {/* The desktop's actions for each state: open, stop, follow up. */}
      <div className="q-ph-sa-acts">
        <button
          type="button"
          className="q-btn secondary sm"
          disabled={!view.child_thread_id}
          data-phone-subagent-open
          onClick={() => {
            openSubagentThread(view, via);
          }}
        >
          {t("subagents.details.openThread")}
        </button>
        {ended ? null : (
          <button
            type="button"
            className="q-btn ghost sm"
            disabled={cancelling === stopKey}
            data-phone-subagent-stop
            onClick={() => {
              if (via) void stopNestedSubagent({ ...rowFromView(view), via });
              else void cancelSubagent(view);
            }}
          >
            {t("subagents.details.cancel")}
          </button>
        )}
        {waiting ? (
          <button type="button" className="q-btn primary sm" onClick={onReview}>
            {t("threadShell:approval.phone.review")}
          </button>
        ) : null}
      </div>
      <MovedSubagent view={view} />
      {ended && !via && landingOf(view) === null ? <FollowUp view={view} /> : null}
    </SubagentRow>
  );
}

/** One of the harness's own subagents on the phone (ADR-155). */
function PhoneNativeSubagent({
  row,
  thread,
  now,
  onReview,
  onTranscript,
}: {
  row: Row;
  thread: ThreadSummary;
  now: number;
  onReview: () => void;
  onTranscript: () => void;
}) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const waiting = row.status === "waiting";
  const failed = row.status === "failed";
  const native = row.source.kind === "native" ? row.source.subagent : null;
  const detail = native?.activity && row.active ? ` · ${native.activity}` : "";
  return (
    <SubagentRow
      child
      selected={waiting}
      glyph={
        failed ? (
          <CircleXIcon className="q-icon q-danger" strokeWidth={1.5} aria-hidden />
        ) : row.status === "completed" ? (
          <CheckIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        ) : row.status === "stopped" ? (
          <CircleSlashIcon className="q-icon q-faint" strokeWidth={1.5} aria-hidden />
        ) : (
          <AgentGlyph
            glyph={glyphForAgentState(waiting ? "awaiting_approval" : "thinking")}
            size={14}
          />
        )
      }
      title={row.title}
      byline={
        <>
          {harnessLabel(native?.harness ?? thread.harness)}
          {row.model ? ` · ${row.model}` : ""} · {elapsedLabel(row, now)}
        </>
      }
      status={`${rowStatusLabel(row)}${detail}`}
      tone={waiting ? "accent" : failed ? "danger" : undefined}
    >
      <div className="q-ph-sa-acts">
        <button type="button" className="q-btn secondary sm" onClick={onTranscript}>
          {t("subagents.transcript.open")}
        </button>
        {row.active ? (
          <button
            type="button"
            className="q-btn ghost sm"
            data-phone-subagent-stop
            onClick={() => {
              if (row.via) void stopNestedSubagent(row);
              else if (native) void stopNativeSubagent(thread.thread_id, native.task_id);
            }}
          >
            {t("subagents.details.cancel")}
          </button>
        ) : null}
        {waiting ? (
          <button type="button" className="q-btn primary sm" onClick={onReview}>
            {t("threadShell:approval.phone.review")}
          </button>
        ) : null}
      </div>
    </SubagentRow>
  );
}

/** The sheet has no editor to open a file in. */
const noOpen = () => undefined;

/**
 * On a phone the right panel becomes one sheet: Changes and Subagents share a
 * segmented control. Files and the editor are desktop surfaces, and the sheet
 * says so rather than half-rendering them.
 */
export function PhonePanelSheet({
  thread,
  initialTab,
  onClose,
  onReview,
}: {
  thread: ThreadSummary;
  initialTab: "changes" | "subagents" | "preview" | "device";
  onClose: () => void;
  onReview?: () => void;
}) {
  const { t } = useTranslation(["thread", "threadShell", "common"]);
  const threadHostName = useApp((state) => state.hosts[thread.host]?.name ?? thread.host);
  const [tab, setTab] = useState(initialTab);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  // The sheet draws one file's diff: only that one is requested.
  const changes = usePanelChanges(thread, tab === "changes" ? { path: selectedPath } : "none");
  const files = changes.changes?.files ?? [];
  const activeFile = files.find((file) => file.path === selectedPath) ?? files[0] ?? null;
  const subagents = useSubagentCount(thread.thread_id);
  const { active, finished, total, rows } = useSubagentRows(thread.thread_id);
  const [showFinished, setShowFinished] = useState(false);
  // A harness subagent's transcript, shown in place of the list (ADR-156).
  const [reading, setReading] = useState<string | null>(null);
  const [open, setOpen] = useState(true);
  const readingRow = reading ? rows.find((row) => row.key === reading) : undefined;
  const transcript = tab === "subagents" && readingRow?.source.kind === "native";
  const now = useNow(tab === "subagents" && active.length > 0);
  const preview = useApp((state) => state.ui.preview);
  const previewPath = preview?.threadId === thread.thread_id ? preview.path : null;
  const previewServer = preview?.threadId === thread.thread_id ? (preview.server ?? null) : null;

  const devicesOn = useDevicesEnabled(useFrontClient()) === true;
  useEffect(() => setTab(initialTab), [initialTab]);
  const listRead = useSubagentStore((state) => state.byThread[thread.thread_id]?.loaded ?? false);
  useEffect(() => {
    if (tab === "subagents" && !listRead) void loadSubagents(thread.thread_id);
  }, [tab, thread.thread_id, listRead]);
  // A subagent line in the timeline asked for its transcript.
  const focus = useSubagentStore((state) => state.focus);
  const focusTranscript = useSubagentStore((state) => state.focusTranscript);
  useEffect(() => {
    if (!focus) return;
    setTab("subagents");
    setReading(focusTranscript ? focus : null);
    clearSubagentFocus();
  }, [focus, focusTranscript]);

  const review = () => {
    onClose();
    onReview?.();
  };
  const renderRow = (row: Row) =>
    row.source.kind === "rein" ? (
      <PhoneSubagent
        key={row.key}
        view={row.source.view}
        {...(row.via ? { via: row.via } : {})}
        parentThreadId={thread.thread_id}
        onReview={review}
      />
    ) : (
      <PhoneNativeSubagent
        key={row.key}
        row={row}
        thread={thread}
        now={now}
        onReview={review}
        onTranscript={() => setReading(row.key)}
      />
    );

  const currentTurn = changes.turns.find((turn) => turn.id === changes.turnId);
  const turnLabel = currentTurn
    ? currentTurn.label
    : changes.turns.length === 0
      ? t("changes.noTurns")
      : t("changes.phone.allTurns", { count: changes.turns.length });

  return (
    <>
      <Sheet
        open={open}
        onOpenChange={(next, details) => {
          // Back, which reaches a sheet as Escape, leaves a transcript for the
          // list first (ADR-260).
          if (!next && details.reason === "escape-key" && transcript) setReading(null);
          else setOpen(next);
        }}
        onOpenChangeComplete={(shown) => (shown ? undefined : onClose())}
      >
        <SheetContent size="large" initialFocus="content">
          <SheetTitle className="sr-only">{t("threadShell:panel.label")}</SheetTitle>
          <div className="flex h-11 shrink-0 items-center px-2">
            <span className="w-16 shrink-0" />
            <span className="min-w-0 flex-1 truncate text-center text-lg font-semibold" dir="auto">
              {thread.title}
            </span>
            <SheetClose className="hit-area relative inline-flex h-11 min-w-16 shrink-0 items-center justify-end rounded-md ps-3 pe-2 text-lg text-accent-tx outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-ring">
              {t("common:done")}
            </SheetClose>
          </div>
          <Tabs
            className="shrink-0 px-4 pb-2.5"
            value={tab}
            onValueChange={(value) => {
              if (
                value !== "changes" &&
                value !== "preview" &&
                value !== "subagents" &&
                value !== "device"
              )
                return;
              if (value !== "changes") setPanelTab(value);
              setTab(value);
            }}
          >
            <TabsList
              variant="segmented"
              aria-label={t("changes.phone.tabs")}
              className="flex w-full [&>[data-slot=tabs-tab]]:min-w-0 [&>[data-slot=tabs-tab]]:flex-1"
            >
              <TabsTab value="changes">
                {t("panel.changes")}
                {files.length > 0 ? <TabsCount>{formatNumber(files.length)}</TabsCount> : null}
              </TabsTab>
              {/* Always a segment: with nothing open it lists the thread's dev
                  servers or says why it can't (none running, the tunnel off,
                  a computer to update), ADR-158. */}
              <TabsTab value="preview">{t("threadShell:panel.preview")}</TabsTab>
              <TabsTab value="subagents">
                {t("panel.subagents")}
                {subagents.total > 0 ? (
                  <TabsCount>{formatNumber(subagents.total)}</TabsCount>
                ) : null}
                {subagents.waiting > 0 ? (
                  <span className="q-pip" role="img" aria-label={t("panel.needsYou")} />
                ) : null}
              </TabsTab>
              {/* The computer's devices (ADR-153), while its Labs switch is on. */}
              {devicesOn || tab === "device" ? (
                <TabsTab value="device">{t("panel.device")}</TabsTab>
              ) : null}
            </TabsList>
          </Tabs>

          {tab === "device" ? (
            <DevicePanel thread={thread} variant="phone" />
          ) : tab === "preview" ? (
            <PreviewPanel
              key={`${thread.thread_id}:${previewPath ?? "empty"}`}
              thread={thread}
              path={previewPath}
              server={previewServer}
              variant="phone"
            />
          ) : tab === "subagents" && readingRow?.source.kind === "native" ? (
            <div className="q-ph-body">
              <NativeTranscript
                thread={thread}
                subagent={readingRow.source.subagent}
                row={readingRow}
                threadId={readingThreadId(thread, readingRow)}
                onBack={() => setReading(null)}
              />
            </div>
          ) : tab === "subagents" ? (
            <div className="q-ph-body">
              <div className="q-ph-gh" style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <span>
                  {subagents.total === 0
                    ? t("subagents.none")
                    : subagents.waiting > 0
                      ? `${t("subagents.count", { count: subagents.total })} · ${t("subagents.waiting", { count: subagents.waiting })}`
                      : t("subagents.count", { count: subagents.total })}
                </span>
                <span className="grow" />
                <button
                  type="button"
                  className="q-btn ghost sm q-inline-end"
                  onClick={openDelegate}
                >
                  <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  {t("subagents.delegate")}
                </button>
              </div>
              {total === 0 ? (
                <div className="q-empty q-sub-empty">
                  <h3>{t("subagents.emptyTitle")}</h3>
                  <p>{t("subagents.emptyBody", { harness: harnessLabel(thread.harness) })}</p>
                  <button type="button" className="q-btn secondary" onClick={openDelegate}>
                    <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                    {t("subagents.delegate")}
                  </button>
                </div>
              ) : (
                <>
                  <div className="q-ph-group">
                    <SubagentRow
                      glyph={
                        <AgentGlyph glyph={glyphForAgentState(thread.agent_state)} size={14} />
                      }
                      title={thread.title}
                      byline={
                        <>
                          <EntityAvatar
                            seed={machineSeed(thread.host)}
                            kind="machine"
                            label={threadHostName}
                            size={14}
                          />
                          {threadHostName} · {harnessLabel(thread.harness)}
                        </>
                      }
                      status={t("subagents.phone.parent", {
                        state: glyphForAgentState(thread.agent_state).label,
                      })}
                    />
                    {active.map(renderRow)}
                    {finished.length > 0 ? (
                      <button
                        type="button"
                        className="q-ph-li q-sub-fold"
                        aria-expanded={showFinished}
                        onClick={() => setShowFinished(!showFinished)}
                      >
                        <ChevronRightIcon
                          className="q-icon s14"
                          strokeWidth={1.5}
                          aria-hidden
                          style={showFinished ? { transform: "rotate(90deg)" } : undefined}
                        />
                        {t("subagents.finished", { count: finished.length })}
                      </button>
                    ) : null}
                    {showFinished ? finished.map(renderRow) : null}
                  </div>
                  <p className="q-ph-note" style={{ marginTop: -8 }}>
                    {t("subagents.phone.note")}
                  </p>
                </>
              )}
            </div>
          ) : (
            <div className="q-ph-body">
              <div className="q-ph-sum">
                <Menu>
                  <MenuTrigger className="q-btn secondary sm" disabled={changes.turns.length === 0}>
                    {turnLabel}{" "}
                    <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  </MenuTrigger>
                  <MenuContent align="start" className="w-44">
                    <MenuRadioGroup
                      value={changes.turnId ?? null}
                      onValueChange={(id: string) => changes.selectTurn(id)}
                    >
                      <MenuGroupLabel>{t("changes.turn")}</MenuGroupLabel>
                      {changes.turns.map((turn) => (
                        <MenuRadioItem key={turn.id} value={turn.id} closeOnSelect>
                          {turn.label}
                        </MenuRadioItem>
                      ))}
                    </MenuRadioGroup>
                  </MenuContent>
                </Menu>
                <span className="grow" />
                <span className="q-num q-pm">
                  <span className="q-add">+{changes.added}</span>{" "}
                  <span className="q-del">−{changes.removed}</span>
                </span>
              </div>
              <div className="q-ph-gh" style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <EntityAvatar
                  seed={harnessSeed(thread.host, thread.harness)}
                  kind="harness"
                  label={harnessLabel(thread.harness)}
                  size={14}
                />
                {t("changes.phone.since", {
                  harness: harnessLabel(thread.harness),
                  host: threadHostName,
                  time: absoluteTime(thread.last_activity),
                })}
              </div>
              {changes.error ? (
                <p className="q-ph-note">{changes.error}</p>
              ) : files.length === 0 && changes.loading ? (
                <LoadingState label={t("changes.phone.loading")} bodyClassName="q-ph-group">
                  {["58%", "44%", "66%"].map((width) => (
                    <div key={width} className="q-ph-li">
                      <Skeleton shape="block" width={18} height={18} style={{ borderRadius: 4 }} />
                      <span className="grow">
                        <Skeleton width={width} height={11} />
                      </span>
                      <Skeleton width={44} height={10} />
                    </div>
                  ))}
                </LoadingState>
              ) : files.length === 0 ? (
                <p className="q-ph-note">{t("changes.phone.empty")}</p>
              ) : (
                <>
                  <div className="q-ph-group">
                    {files.map((file) => {
                      const { directory, name } = splitPath(file.path);
                      const isSelected = activeFile?.path === file.path;
                      return (
                        <button
                          key={file.path}
                          type="button"
                          className={`q-ph-li${isSelected ? " sel" : ""}`}
                          aria-current={isSelected ? "true" : undefined}
                          onClick={() => setSelectedPath(file.path)}
                        >
                          <span className="q-faint">
                            <FileIcon className="q-icon s18" strokeWidth={1.5} aria-hidden />
                          </span>
                          <span
                            className="grow q-mono"
                            style={{
                              fontSize: 14,
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                              whiteSpace: "nowrap",
                            }}
                          >
                            <span className="q-faint">{directory}</span>
                            {name}
                          </span>
                          <span className="q-num q-pm">
                            <span className="q-add">+{file.added}</span>{" "}
                            <span className="q-del">−{file.removed}</span>
                          </span>
                        </button>
                      );
                    })}
                  </div>
                  {activeFile ? (
                    <>
                      <div className="q-ph-gh q-mono" style={{ fontSize: 13 }}>
                        {activeFile.path}
                      </div>
                      <div className="q-ph-diff">
                        <FileDiff
                          bare
                          compact
                          path={activeFile.path}
                          diff={changes.diffs[activeFile.path] ?? null}
                          added={activeFile.added}
                          removed={activeFile.removed}
                          loading={!(activeFile.path in changes.diffs)}
                          onOpen={noOpen}
                        />
                      </div>
                    </>
                  ) : null}
                </>
              )}
              <p className="q-ph-desktop-only">{t("changes.phone.desktopOnly")}</p>
            </div>
          )}
        </SheetContent>
      </Sheet>
      <DelegateDialog thread={thread} />
    </>
  );
}
