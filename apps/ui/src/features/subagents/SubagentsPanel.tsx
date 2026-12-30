import "@/styles/panels.css";
import "@/styles/viewParts.css";
import "@/styles/subagents.css";

import {
  CheckIcon,
  ChevronRightIcon,
  CircleSlashIcon,
  CircleXIcon,
  KeyRoundIcon,
  LoaderIcon,
  PlusIcon,
  RefreshCwIcon,
  ScrollTextIcon,
  SquareIcon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { SwapLabel } from "@/components/common/SwapLabel";
import { LoadingState } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type { NativeSubagent, SubagentState, SubagentView, ThreadSummary } from "@/gen";
import { useKeptScroll } from "@/hooks/use-kept-scroll";
import { glyphForAgentState } from "@/lib/agentGlyph";
import {
  harnessLabel,
  harnessSeed,
  machineSeed,
  subagentSeed,
  threadHarnessLabel,
} from "@/lib/entities";
import { formatTokens } from "@/lib/format";
import { formatNumber, i18n } from "@/lib/i18n";
import { frontMachine, useApp } from "@/lib/store/appStore";
import { ownedKey, pageOwner } from "@/lib/store/pageOwner";
import { modeLabel } from "@/lib/threadControls";
import { cn } from "@/lib/utils";

import { DelegateDialog } from "./DelegateDialog";
import { landingOf, MovedSubagent } from "./MovedSubagent";
import { NativeTranscript } from "./NativeTranscript";
import {
  openSubagentThread,
  readingThreadId,
  subagentComputer,
  subagentMachine,
  unreachableLabel,
} from "./remoteSubagents";
import { SubagentHoverCard } from "./SubagentHoverCard";
import {
  cancelSubagent,
  followUpSubagent,
  stopNativeSubagent,
  stopNestedSubagent,
} from "./subagentActions";
import {
  elapsedLabel,
  rowFromView,
  rowStatusLabel,
  type SubagentRow,
  subagentTitle,
} from "./subagentRows";
import {
  clearSubagentFocus,
  loadSubagents,
  openDelegate,
  subagentStore,
  useNow,
  useSubagentError,
  useSubagentLoading,
  useSubagentRows,
  useSubagentStore,
} from "./subagentStore";

function stateLabel(view: SubagentView): string {
  return i18n.t(`threadShell:subagents.state.${view.state}`);
}

function isTerminal(state: SubagentState): boolean {
  return (
    state === "completed" ||
    state === "failed" ||
    state === "cancelled" ||
    state === "budget_exceeded"
  );
}

function elapsedText(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1_000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

function progressLine(view: SubagentView): string {
  const tokenText = i18n.t("thread:subagents.tokens", {
    tokens: formatTokens(view.progress.tokens),
  });
  if (view.state === "awaiting_approval") {
    const cap = view.budget.max_turns;
    const turn = view.progress.turns_started + 1;
    return cap
      ? `${i18n.t("thread:subagents.turnOf", { turn, cap })} · ${tokenText}`
      : `${tokenText} · ${i18n.t("thread:subagents.waitingOnYou")}`;
  }
  if (view.state === "failed" || view.state === "budget_exceeded") {
    return view.result?.error ?? stateLabel(view);
  }
  if (view.state === "starting") return view.progress.current ?? stateLabel(view);
  return `${tokenText}${view.progress.current ? ` · ${view.progress.current}` : ""}`;
}

function budgetPercent(view: SubagentView): number {
  const ratios: number[] = [];
  if (view.budget.max_turns && view.budget.max_turns > 0) {
    ratios.push(view.progress.turns_started / view.budget.max_turns);
  }
  if (view.budget.max_tokens && view.budget.max_tokens > 0) {
    ratios.push(view.progress.tokens / view.budget.max_tokens);
  }
  if (view.budget.max_wall_time_secs && view.budget.max_wall_time_secs > 0) {
    ratios.push(view.progress.elapsed_ms / 1_000 / view.budget.max_wall_time_secs);
  }
  if (ratios.length === 0) return 0;
  return Math.min(100, Math.max(0, Math.round(Math.max(...ratios) * 100)));
}

function rowGlyph(row: SubagentRow) {
  switch (row.status) {
    case "failed":
      return <CircleXIcon className="q-icon s14 q-danger" strokeWidth={1.5} aria-hidden />;
    case "completed":
      return <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />;
    case "stopped":
      return <CircleSlashIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />;
    default:
      if (row.source.kind === "rein") {
        return <AgentGlyph glyph={glyphForAgentState(row.source.view.agent_state)} size={14} />;
      }
      return (
        <AgentGlyph
          glyph={glyphForAgentState(row.status === "waiting" ? "awaiting_approval" : "thinking")}
          size={14}
        />
      );
  }
}

/** What a harness subagent is doing, or how it ended. */
function nativeLine(subagent: NativeSubagent, row: SubagentRow): string {
  const parts: string[] = [];
  if (row.status === "waiting") parts.push(i18n.t("thread:subagents.waitingOnYou"));
  else if (row.active && subagent.activity) parts.push(subagent.activity);
  if (subagent.tool_uses > 0) {
    parts.push(i18n.t("thread:subagents.native.toolUses", { count: subagent.tool_uses }));
  }
  if (subagent.tokens > 0) {
    parts.push(i18n.t("thread:subagents.tokens", { tokens: formatTokens(subagent.tokens) }));
  }
  return parts.join(" · ");
}

function SubagentNode({
  row,
  thread,
  now,
  selected,
  onSelect,
}: {
  row: SubagentRow;
  thread: ThreadSummary;
  now: number;
  selected: boolean;
  onSelect: () => void;
}) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const view = row.source.kind === "rein" ? row.source.view : null;
  const native = row.source.kind === "native" ? row.source.subagent : null;
  const host = view?.host ?? row.via?.host ?? thread.host;
  const harness = view?.harness ?? native?.harness ?? row.via?.harness ?? thread.harness;
  const hosts = useApp((state) => state.hosts);
  // A child on another computer names that computer and wears its face, and
  // so do the subagents nested in it (ADR-157).
  const computer = subagentComputer(
    view ? subagentMachine(view, row.via) : (row.via ?? { host }),
    hosts,
  );
  const hostName = computer.name;
  const percent = view ? budgetPercent(view) : 0;
  const waiting = row.status === "waiting";
  const unreachable = view ? unreachableLabel(subagentMachine(view, row.via)) : null;
  const line = view ? progressLine(view) : native ? nativeLine(native, row) : "";
  const cancelling = useSubagentStore((state) => state.cancelling);
  const stopKey = row.via ? row.key : view ? view.subagent_id : `native:${native?.task_id ?? ""}`;
  const stopping = cancelling === stopKey;
  const stop = () => {
    if (cancelling !== null) return;
    if (row.via) void stopNestedSubagent(row);
    else if (view) void cancelSubagent(view);
    else if (native) void stopNativeSubagent(thread.thread_id, native.task_id);
  };
  // Deeper rows indent one step each, at most three, as T3 Code's panel does.
  const depth = Math.min(row.depth, 3);
  return (
    <li
      className={cn("q-node", "q-sub-node", selected && "sel", row.depth > 1 && "kid2")}
      style={{ ["--d" as string]: depth - 1 }}
      data-subagent-row={row.key}
    >
      <SubagentHoverCard row={row} harness={thread.harness}>
        <button type="button" className="q-sub-pick" aria-pressed={selected} onClick={onSelect}>
          <span className="gl">{rowGlyph(row)}</span>
          <span className="bd">
            <span className="t">
              <span dir="auto" title={row.title}>
                {row.title}
              </span>
              <span className="q-faint q-num" style={{ fontSize: 12 }}>
                {elapsedLabel(row, now)}
              </span>
            </span>
            <span className="w">
              {view ? (
                <EntityAvatar
                  seed={subagentSeed(view.host, thread.thread_id, view.subagent_id)}
                  kind="subagent"
                  label={t("subagents.avatar")}
                  size={14}
                />
              ) : null}
              <EntityAvatar seed={computer.seed} kind="machine" label={hostName} size={14} />
              {hostName} ·{" "}
              <EntityAvatar
                seed={harnessSeed(host, harness)}
                kind="harness"
                label={harnessLabel(harness)}
                size={12}
              />{" "}
              {harnessLabel(harness)}
              {row.model ? <span className="q-mono"> · {row.model}</span> : null}
            </span>
            <span className="s q-num">
              {unreachable ? (
                <span className="q-faint" data-subagent-unreachable>
                  {unreachable} ·{" "}
                </span>
              ) : null}
              {waiting ? (
                <span className="q-accent" style={{ fontWeight: 500 }}>
                  {rowStatusLabel(row)}
                </span>
              ) : (
                rowStatusLabel(row)
              )}
              {line ? ` · ${line}` : ""}
            </span>
            {percent > 0 && view?.state === "running" ? (
              <span
                className="prog"
                role="progressbar"
                aria-label={t("subagents.budgetUsed", {
                  percent: formatNumber(percent / 100, { style: "percent" }),
                })}
                aria-valuenow={percent}
                aria-valuemin={0}
                aria-valuemax={100}
              >
                <i style={{ width: `${percent}%` }} />
              </span>
            ) : null}
          </span>
        </button>
      </SubagentHoverCard>
      {row.active ? (
        <span className="q-sub-acts">
          <Tip label={t("subagents.stopRow", { name: row.title })}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("subagents.stopRow", { name: row.title })}
              disabled={cancelling !== null}
              data-subagent-action="stop"
              onClick={stop}
            >
              {stopping ? (
                <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
              ) : (
                <SquareIcon className="q-icon s12 q-danger" strokeWidth={1.75} aria-hidden />
              )}
            </button>
          </Tip>
        </span>
      ) : null}
    </li>
  );
}

/** Details of one of the harness's own subagents (ADR-155). */
function NativeDetails({
  row,
  subagent,
  thread,
  now,
  onOpenTranscript,
}: {
  row: SubagentRow;
  subagent: NativeSubagent;
  thread: ThreadSummary;
  now: number;
  onOpenTranscript: () => void;
}) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const [confirming, setConfirming] = useState<string | null>(null);
  const cancelling = useSubagentStore((state) => state.cancelling);
  const stopping = cancelling === (row.via ? row.key : `native:${subagent.task_id}`);
  const harness = subagent.harness ?? row.via?.harness ?? thread.harness;
  return (
    <div className="q-insp-sec">
      <h3>{subagent.title}</h3>
      <dl className="q-kv">
        <dt>{t("threadShell:subagents.native.status.label")}</dt>
        <dd>
          {rowStatusLabel(row)} · {elapsedLabel(row, now)}
        </dd>
        <dt>{t("subagents.details.runsOn")}</dt>
        <dd>
          {harnessLabel(harness)} ·{" "}
          {subagent.background
            ? t("subagents.native.background")
            : t("subagents.native.foreground")}
        </dd>
        <dt>{t("subagents.details.model")}</dt>
        <dd className="q-mono">{subagent.model || t("subagents.details.parentDefault")}</dd>
        {subagent.agent_type ? (
          <>
            <dt>{t("subagents.native.type")}</dt>
            <dd className="q-mono">{subagent.agent_type}</dd>
          </>
        ) : null}
        <dt>{t("subagents.details.progress")}</dt>
        <dd className="q-num">
          {t("subagents.native.toolUses", { count: subagent.tool_uses })} ·{" "}
          {t("subagents.tokens", { tokens: formatTokens(subagent.tokens) })}
        </dd>
        <dt>{t("subagents.details.approvals")}</dt>
        <dd>{t("subagents.native.approvals")}</dd>
      </dl>
      {subagent.prompt ? (
        <details className="q-sub-text">
          <summary>{t("subagents.native.task")}</summary>
          <p className="q-sub-body">{subagent.prompt}</p>
        </details>
      ) : null}
      {subagent.summary ? (
        <details className="q-sub-text" open>
          <summary>{t("subagents.native.report")}</summary>
          <p className="q-sub-body">{subagent.summary}</p>
        </details>
      ) : null}
      <div style={{ display: "flex", gap: 6, marginTop: 14, flexWrap: "wrap" }}>
        <button type="button" className="q-btn secondary" onClick={onOpenTranscript}>
          <ScrollTextIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("subagents.transcript.open")}
        </button>
        {row.active ? (
          confirming === subagent.task_id ? (
            <>
              <button type="button" className="q-btn ghost" onClick={() => setConfirming(null)}>
                {t("subagents.details.keepRunning")}
              </button>
              <button
                type="button"
                className="q-btn danger"
                disabled={stopping}
                onClick={() => {
                  setConfirming(null);
                  if (row.via) void stopNestedSubagent(row);
                  else void stopNativeSubagent(thread.thread_id, subagent.task_id);
                }}
              >
                <SwapLabel
                  labels={[t("subagents.native.stop"), t("header.stopping")]}
                  on={stopping}
                />
              </button>
            </>
          ) : (
            <button
              type="button"
              className="q-btn ghost"
              onClick={() => setConfirming(subagent.task_id)}
            >
              {t("subagents.native.stop")}
            </button>
          )
        ) : null}
      </div>
      {row.active ? null : (
        // T3 Code keeps a harness's own subagents read-only: only the thread
        // that ran them can ask for more.
        <p className="q-faint q-sub-note" data-subagent-no-follow-up>
          {t("subagents.followUp.native", { harness: harnessLabel(harness) })}
        </p>
      )}
    </div>
  );
}

function Details({ view, via }: { view: SubagentView; via?: SubagentView }) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const hosts = useApp((state) => state.hosts);
  const machine = subagentMachine(view, via);
  const launch = view.launch;
  // Came with a thread that moved here (ADR-279): a record to read.
  const moved = landingOf(view) !== null;
  const hostName = subagentComputer(machine, hosts).name;
  const unreachable = unreachableLabel(machine);
  const [confirmingId, setConfirmingId] = useState<string | null>(null);
  const confirming = confirmingId === view.subagent_id;
  const cancelling = useSubagentStore((state) => state.cancelling);
  const stopKey = via ? `sa:${view.subagent_id}` : view.subagent_id;
  const cancel = () => {
    if (via) void stopNestedSubagent({ ...rowFromView(view), via });
    else void cancelSubagent(view);
  };

  const budget = [
    view.budget.max_turns ? t("subagents.details.turns", { count: view.budget.max_turns }) : null,
    view.budget.max_wall_time_secs
      ? t("subagents.details.minutes", { count: Math.round(view.budget.max_wall_time_secs / 60) })
      : null,
    view.budget.max_tokens
      ? t("subagents.tokens", { tokens: formatTokens(view.budget.max_tokens) })
      : null,
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <div className="q-insp-sec">
      <h3>{subagentTitle(view)}</h3>
      {launch?.title ? (
        <details className="q-sub-text">
          <summary>{t("subagents.native.task")}</summary>
          <p className="q-sub-body">{view.task}</p>
        </details>
      ) : null}
      <dl className="q-kv">
        {launch?.role ? (
          <>
            <dt>{t("subagents.details.role")}</dt>
            <dd>{launch.role}</dd>
          </>
        ) : null}
        <dt>{t("subagents.details.runsOn")}</dt>
        <dd>
          {hostName} · {threadHarnessLabel(view.harness, launch?.agent_id)}
          {unreachable ? <span className="q-faint"> · {unreachable}</span> : null}
        </dd>
        <dt>{t("subagents.details.model")}</dt>
        <dd className="q-mono">{view.model || t("subagents.details.parentDefault")}</dd>
        <dt>{t("subagents.details.context")}</dt>
        <dd>
          {view.context.kind === "summary"
            ? t("subagents.details.summary")
            : view.context.kind === "files"
              ? t("subagents.details.files", { count: view.context.paths.length })
              : t("subagents.details.none")}
        </dd>
        <dt>{t("subagents.details.workspace")}</dt>
        <dd>
          {view.isolation === "worktree"
            ? (view.branch ?? t("subagents.details.worktree"))
            : t("subagents.details.shared")}
          {view.workspace_path ? (
            <span className="q-faint q-mono"> · {view.workspace_path}</span>
          ) : null}
        </dd>
        <dt>{t("subagents.details.budget")}</dt>
        <dd className="q-num">{budget || t("subagents.details.defaults")}</dd>
        <dt>{t("subagents.details.progress")}</dt>
        <dd className="q-num">
          {t("subagents.details.turns", { count: view.progress.turns_completed })} ·{" "}
          {t("subagents.tokens", { tokens: formatTokens(view.progress.tokens) })} ·{" "}
          {elapsedText(view.progress.elapsed_ms)}
        </dd>
        {moved ? null : (
          <>
            <dt>{t("subagents.details.approvals")}</dt>
            <dd>
              {launch?.plan
                ? modeLabel("plan")
                : launch?.mode
                  ? t("subagents.details.limited", { mode: modeLabel(launch.mode) })
                  : t("subagents.details.inherited")}
            </dd>
            <dt>{t("subagents.details.credential")}</dt>
            <dd style={{ display: "flex", alignItems: "center", gap: 4 }}>
              <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />{" "}
              {view.credential.shared_with_parent
                ? t("subagents.details.sharedWithParent", { label: view.credential.label })
                : view.credential.label}
            </dd>
          </>
        )}
      </dl>
      <MovedSubagent view={view} />
      <div style={{ display: "flex", gap: 6, marginTop: 14, flexWrap: "wrap" }}>
        <button
          type="button"
          className="q-btn secondary"
          disabled={!view.child_thread_id}
          onClick={() => {
            openSubagentThread(view, via);
          }}
        >
          {t("subagents.details.openThread")}
        </button>
        {!isTerminal(view.state) ? (
          confirming ? (
            <>
              <button type="button" className="q-btn ghost" onClick={() => setConfirmingId(null)}>
                {t("subagents.details.keepRunning")}
              </button>
              <button
                type="button"
                className="q-btn danger"
                disabled={cancelling === stopKey}
                onClick={cancel}
              >
                <SwapLabel
                  labels={[t("subagents.details.cancel"), t("header.stopping")]}
                  on={cancelling === stopKey}
                />
              </button>
            </>
          ) : (
            <button
              type="button"
              className="q-btn ghost"
              onClick={() => setConfirmingId(view.subagent_id)}
            >
              {t("subagents.details.cancel")}
            </button>
          )
        ) : null}
      </div>
      {isTerminal(view.state) && !via && !moved ? <FollowUp view={view} /> : null}
    </div>
  );
}

/**
 * A follow-up for a finished subagent (T3 Code's follow-up): its thread
 * continues with this message, on its own computer, and the row follows the
 * new turn.
 */
export function FollowUp({ view }: { view: SubagentView }) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const send = async () => {
    if (!text.trim() || sending) return;
    setSending(true);
    const ok = await followUpSubagent(view, text);
    setSending(false);
    if (ok) setText("");
  };
  return (
    <form
      className="q-sub-follow"
      data-subagent-follow-up
      onSubmit={(event) => {
        event.preventDefault();
        void send();
      }}
    >
      <label className="q-faint" htmlFor={`follow-up-${view.subagent_id}`}>
        {t("subagents.followUp.label")}
      </label>
      <textarea
        id={`follow-up-${view.subagent_id}`}
        className="q-input q-sub-follow-in"
        rows={2}
        value={text}
        placeholder={t("subagents.followUp.placeholder")}
        disabled={sending}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={(event) => {
          // An IME's confirming Enter (Safari: keyCode 229) never submits.
          if (event.nativeEvent.isComposing || event.keyCode === 229) return;
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            void send();
          }
        }}
      />
      <div style={{ display: "flex", justifyContent: "flex-end" }}>
        <button type="submit" className="q-btn secondary" disabled={!text.trim() || sending}>
          <SwapLabel labels={[t("subagents.followUp.send"), t("stream.sending")]} on={sending} />
        </button>
      </div>
    </form>
  );
}

function SubagentSkeleton() {
  const { t } = useTranslation(["thread", "threadShell"]);
  return (
    <LoadingState label={t("subagents.loading")} bodyClassName="q-tree">
      {[0, 1, 2].map((row) => (
        <div className="q-node" key={row} style={{ pointerEvents: "none" }}>
          <span className="gl">
            <span className="q-skel" style={{ width: 12, height: 12, borderRadius: "50%" }} />
          </span>
          <div className="bd">
            <span className="q-skel" style={{ height: 11, width: `${68 - row * 8}%` }} />
            <span className="q-skel" style={{ height: 9, width: `${44 + row * 5}%` }} />
          </div>
        </div>
      ))}
    </LoadingState>
  );
}

/**
 * Which row the panel shows details for: the person's pick while it is still
 * listed, else a subagent waiting on them, else the newest live one, else the
 * newest finished one.
 */
function pickSelected(
  rows: SubagentRow[],
  active: SubagentRow[],
  finished: SubagentRow[],
  chosen: string | null,
): SubagentRow | null {
  if (chosen) {
    const row = rows.find((candidate) => candidate.key === chosen);
    if (row) return row;
  }
  return active.find((row) => row.status === "waiting") ?? active[0] ?? finished[0] ?? null;
}

/**
 * Desktop right-panel tab: every subagent of the thread, past and present
 * (ADR-155). Live ones on top, finished ones folded under a count.
 */
export function SubagentsPanel({ thread }: { thread: ThreadSummary }) {
  const { t } = useTranslation(["thread", "threadShell", "common"]);
  const threadHostName = useApp((state) => state.hosts[thread.host]?.name ?? thread.host);
  const { rows, active, finished, waiting, total } = useSubagentRows(thread.thread_id);
  const loading = useSubagentLoading(thread.thread_id);
  const error = useSubagentError(thread.thread_id);
  const spawned = useSubagentStore((state) => state.selected);
  const focus = useSubagentStore((state) => state.focus);
  const focusTranscript = useSubagentStore((state) => state.focusTranscript);
  const [chosen, setChosen] = useState<string | null>(null);
  const [showFinished, setShowFinished] = useState(false);
  // The row whose transcript fills the tab, T3 Code's side thread (ADR-156).
  const [reading, setReading] = useState<string | null>(null);
  const now = useNow(active.length > 0);
  const owner = useApp((state) => pageOwner(frontMachine(state)));
  const body = useRef<HTMLDivElement>(null);
  // The list's place; a transcript shown in its stead scrolls by itself.
  useKeptScroll(body, reading ? null : ownedKey(owner, "subagents", thread.thread_id));

  const listRead = useSubagentStore((state) => state.byThread[thread.thread_id]?.loaded ?? false);
  useEffect(() => {
    if (!listRead) void loadSubagents(thread.thread_id);
  }, [thread.thread_id, listRead]);

  // A subagent the person just delegated is the one they want to see.
  useEffect(() => {
    if (spawned) setChosen(`sa:${spawned}`);
  }, [spawned]);

  // A subagent line in the timeline opened the tab on its row.
  useEffect(() => {
    if (!focus) return;
    setChosen(focus);
    setReading(focusTranscript ? focus : null);
    clearSubagentFocus();
  }, [focus, focusTranscript]);

  const selected = pickSelected(rows, active, finished, chosen);
  const readingRow = reading ? rows.find((row) => row.key === reading) : undefined;
  const finishedOpen =
    showFinished || (selected !== null && finished.some((row) => row.key === selected.key));

  const renderRow = (row: SubagentRow) => (
    <SubagentNode
      key={row.key}
      row={row}
      thread={thread}
      now={now}
      selected={selected?.key === row.key}
      onSelect={() => setChosen(row.key)}
    />
  );

  return (
    <>
      <div className="q-rp-bar">
        <span className="q-faint" style={{ fontSize: 12 }}>
          {total === 0
            ? t("subagents.none")
            : waiting > 0
              ? `${t("subagents.count", { count: total })} · ${t("subagents.waiting", { count: waiting })}`
              : t("subagents.count", { count: total })}
        </span>
        <span className="grow" />
        <Tip label={t("subagents.refresh")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("subagents.refresh")}
            onClick={() => void loadSubagents(thread.thread_id, true)}
          >
            <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <button type="button" className="q-btn ghost q-inline-end" onClick={openDelegate}>
          <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("subagents.delegate")}
        </button>
      </div>
      <div ref={body} className="q-rp-body q-scroll">
        {readingRow?.source.kind === "native" ? (
          <NativeTranscript
            thread={thread}
            subagent={readingRow.source.subagent}
            row={readingRow}
            threadId={readingThreadId(thread, readingRow)}
            onBack={() => setReading(null)}
          />
        ) : error && total === 0 ? (
          <div className="q-empty q-sub-empty">
            <h3>{t("subagents.loadFailed")}</h3>
            <p>{error}</p>
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => void loadSubagents(thread.thread_id, true)}
            >
              {t("common:retry")}
            </button>
          </div>
        ) : loading && total === 0 ? (
          <SubagentSkeleton />
        ) : total === 0 ? (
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
            <div className="q-tree">
              <div className="q-node parent">
                <span className="gl">
                  <AgentGlyph glyph={glyphForAgentState(thread.agent_state)} size={14} />
                </span>
                <div className="bd">
                  <div className="t">
                    <span dir="auto" title={thread.title}>
                      {thread.title}
                    </span>
                    <span className="q-faint q-num" style={{ fontSize: 12 }}>
                      {t("subagents.parent")}
                    </span>
                  </div>
                  <div className="w">
                    <EntityAvatar
                      seed={machineSeed(thread.host)}
                      kind="machine"
                      label={threadHostName}
                      size={14}
                    />
                    {threadHostName} ·{" "}
                    <EntityAvatar
                      seed={harnessSeed(thread.host, thread.harness)}
                      kind="harness"
                      label={harnessLabel(thread.harness)}
                      size={12}
                    />{" "}
                    {harnessLabel(thread.harness)}
                  </div>
                  <div className="s q-num">{glyphForAgentState(thread.agent_state).label}</div>
                </div>
              </div>
              {active.length > 0 ? (
                <ul
                  className="q-kids"
                  aria-label={t("subagents.liveLabel")}
                  data-testid="subagents-active"
                >
                  {active.map(renderRow)}
                </ul>
              ) : null}
              {finished.length > 0 ? (
                <>
                  <button
                    type="button"
                    className="q-sub-fold"
                    aria-expanded={finishedOpen}
                    onClick={() => setShowFinished(!finishedOpen)}
                  >
                    <ChevronRightIcon
                      className="q-icon s14"
                      strokeWidth={1.5}
                      aria-hidden
                      style={finishedOpen ? { transform: "rotate(90deg)" } : undefined}
                    />
                    {t("subagents.finished", { count: finished.length })}
                  </button>
                  {finishedOpen ? (
                    <ul
                      className="q-kids"
                      aria-label={t("subagents.finishedLabel")}
                      data-testid="subagents-finished"
                    >
                      {finished.map(renderRow)}
                    </ul>
                  ) : null}
                </>
              ) : null}
            </div>
            {selected?.source.kind === "rein" ? (
              <Details
                key={selected.key}
                view={selected.source.view}
                {...(selected.via ? { via: selected.via } : {})}
              />
            ) : selected?.source.kind === "native" ? (
              <NativeDetails
                row={selected}
                subagent={selected.source.subagent}
                thread={thread}
                now={now}
                onOpenTranscript={() => setReading(selected.key)}
              />
            ) : null}
          </>
        )}
      </div>
      <DelegateDialog thread={thread} />
    </>
  );
}

export function subagentCount(threadId: string): number {
  return Object.keys(subagentStore.getState().byThread[threadId]?.views ?? {}).length;
}
