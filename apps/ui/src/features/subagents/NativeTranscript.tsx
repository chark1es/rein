import { ArrowLeftIcon, RefreshCwIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Markdown } from "@/components/thread/Markdown";
import { ToolCard } from "@/components/thread/ToolCard";
import { LoadingState } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type { NativeSubagent, NativeTranscriptEntry, ThreadSummary } from "@/gen";
import { useBackLayer } from "@/lib/platform/backStack";
import { useNativeTranscript } from "./subagentActions";
import { elapsedLabel, rowStatusLabel, type SubagentRow } from "./subagentRows";
import { useNow } from "./subagentStore";

function Entry({ entry, scope }: { entry: NativeTranscriptEntry; scope: string }) {
  const { t } = useTranslation("thread");
  const item = entry.item;
  // Left out by the daemon: it may hold a secret no longer masked (ADR-157).
  if (entry.withheld) {
    return (
      <p className="q-faint" style={{ fontSize: 12 }} data-transcript-entry="withheld">
        {t("subagents.transcript.withheld")}
      </p>
    );
  }
  switch (item.kind) {
    case "message":
      if (item.role === "user") {
        return (
          <div className="q-sub-tx-ask" data-transcript-entry="prompt">
            {item.text}
          </div>
        );
      }
      return (
        <div className="q-msg" data-transcript-entry="message">
          <Markdown text={item.text} />
        </div>
      );
    case "tool_call":
      return <ToolCard toolCall={item.tool_call} scope={scope} />;
    default:
      return null;
  }
}

/**
 * What one of the harness's own subagents did, read-only (ADR-156): its task,
 * its messages and its tool calls, as the thread shows them. It follows the
 * subagent while it runs, as T3 Code's linked child thread does, and stays
 * readable after a reload because the harness keeps the record.
 */
export function NativeTranscript({
  thread,
  subagent,
  row,
  threadId = thread.thread_id,
  onBack,
}: {
  thread: ThreadSummary;
  subagent: NativeSubagent;
  row: SubagentRow;
  /** The thread whose harness ran it, when not `thread`: a remote child's. */
  threadId?: string;
  onBack: () => void;
}) {
  const { t } = useTranslation("thread");
  const now = useNow(row.active);
  // It stands in place of the list, which Back returns to.
  useBackLayer(true, onBack);
  const { transcript, loading, error, reload } = useNativeTranscript(
    threadId,
    subagent,
    row.active,
  );
  const entries = transcript?.entries ?? [];
  const scope = `native:${threadId}:${subagent.task_id}`;
  return (
    <section className="q-sub-tx" aria-label={t("subagents.transcript.label", { name: row.title })}>
      <div className="q-sub-tx-h">
        <button type="button" className="q-btn ghost q-inline-start" onClick={onBack}>
          <ArrowLeftIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("subagents.transcript.back")}
        </button>
        <span className="q-sub-tx-gap" />
        <Tip label={t("subagents.refresh")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("subagents.refresh")}
            onClick={reload}
          >
            <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      </div>
      <div className="q-sub-tx-title">
        <h3 dir="auto" title={row.title}>
          {row.title}
        </h3>
        <span className="q-faint q-num">
          {[rowStatusLabel(row), row.model, elapsedLabel(row, now)].filter(Boolean).join(" · ")}
        </span>
      </div>
      {loading && !transcript ? (
        <LoadingState label={t("subagents.transcript.loading")} bodyClassName="q-sub-tx-body">
          {[0, 1, 2].map((line) => (
            <span
              key={line}
              className="q-skel"
              style={{ height: 11, width: `${80 - line * 15}%` }}
            />
          ))}
        </LoadingState>
      ) : error && !transcript ? (
        <div className="q-empty q-sub-empty">
          <h3>{t("subagents.transcript.failed")}</h3>
          <p>{error}</p>
        </div>
      ) : transcript && !transcript.found ? (
        <div className="q-empty q-sub-empty">
          <p>
            {(subagent.harness ?? thread.harness) === "opencode"
              ? t("subagents.transcript.unsupported")
              : row.active
                ? t("subagents.transcript.starting")
                : t("subagents.transcript.missing")}
          </p>
          {subagent.summary ? <p className="q-sub-body">{subagent.summary}</p> : null}
        </div>
      ) : (
        <div className="q-sub-tx-body" data-testid="native-transcript">
          {transcript?.truncated ? (
            <p className="q-faint" style={{ fontSize: 12 }}>
              {t("subagents.transcript.truncated")}
            </p>
          ) : null}
          {subagent.prompt && !entries.some((entry) => isPrompt(entry)) ? (
            <div className="q-sub-tx-ask">{subagent.prompt}</div>
          ) : null}
          {entries.map((entry, index) => (
            <Entry
              // Entries only grow at the end; the index is stable for each.
              // biome-ignore lint/suspicious/noArrayIndexKey: entries are append-only.
              key={index}
              entry={entry}
              scope={scope}
            />
          ))}
          {entries.length === 0 ? (
            <p className="q-faint" style={{ fontSize: 12 }}>
              {t("subagents.transcript.empty")}
            </p>
          ) : null}
        </div>
      )}
    </section>
  );
}

function isPrompt(entry: NativeTranscriptEntry): boolean {
  return !entry.withheld && entry.item.kind === "message" && entry.item.role === "user";
}
