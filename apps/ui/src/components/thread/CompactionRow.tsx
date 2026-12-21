/**
 * One compaction of the conversation, as a work-log row (ADR-245): running,
 * completed (tokens before → after, and what started it), failed with its
 * reason, or stopped. It opens to rein's checkpoint and, when the harness
 * showed one, its own summary (collapsed until chosen). The same row on
 * desktop, phone and web.
 */

import type { TFunction } from "i18next";
import { ChevronRightIcon, LayersIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import type { Checkpoint, CheckpointFileRole, CompactionRecord, CompactionTrigger } from "@/gen";
import { formatTokens } from "@/lib/format";
import { formatList } from "@/lib/i18n";
import { cn } from "@/lib/utils";

import "@/styles/compaction.css";

const TRIGGER_KEYS = {
  auto: "compaction.trigger.auto",
  manual: "compaction.trigger.manual",
  overflow: "compaction.trigger.overflow",
  switch: "compaction.trigger.switch",
  fork: "compaction.trigger.fork",
  rewind: "compaction.trigger.rewind",
  move: "compaction.trigger.move",
  import: "compaction.trigger.import",
  lost: "compaction.trigger.lost",
} as const satisfies Record<CompactionTrigger, string>;

const ROLE_KEYS = {
  edited: "compaction.role.edited",
  created: "compaction.role.created",
  read: "compaction.role.read",
} as const satisfies Record<CheckpointFileRole, string>;

/** The plan step statuses the harnesses report, in the active language. */
const STEP_STATUS_KEYS = {
  pending: "compaction.stepStatus.pending",
  in_progress: "compaction.stepStatus.in_progress",
  completed: "compaction.stepStatus.completed",
} as const;

/** A plan step's status as a person reads it: a known one translated, any
 * other (a harness's own word) as it came. */
export function stepStatusLabel(t: TFunction<"thread">, status: string): string {
  const key = STEP_STATUS_KEYS[status as keyof typeof STEP_STATUS_KEYS];
  return key ? t(key) : status;
}

/** The row's one line, in the active language. */
export function compactionTitle(t: TFunction<"thread">, record: CompactionRecord): string {
  const trigger = t(TRIGGER_KEYS[record.trigger]);
  switch (record.status) {
    case "running":
      return t("compaction.running");
    case "failed":
      return record.error
        ? t("compaction.failedWith", { reason: record.error })
        : t("compaction.failed");
    case "stopped":
      return t("compaction.stopped");
    case "completed": {
      if (record.owner === "rein") return t("compaction.fresh", { trigger });
      const before = record.pre_tokens;
      const after = record.post_tokens;
      if (before != null && after != null) {
        return t("compaction.completedTokens", {
          before: formatTokens(before),
          after: formatTokens(after),
          trigger,
        });
      }
      return t("compaction.completed", { trigger });
    }
  }
}

function CheckpointList({ checkpoint }: { checkpoint: Checkpoint }) {
  const { t } = useTranslation("thread");
  const sections: { key: string; title: string; lines: string[] }[] = [
    {
      key: "rules",
      title: t("compaction.sections.rules"),
      lines: checkpoint.constraints.map((item) => `“${item.text}” #${item.src}`),
    },
    {
      key: "errors",
      title: t("compaction.sections.errors"),
      lines: checkpoint.errors.map((error) => `${error.command}: ${error.line} #${error.last_src}`),
    },
    {
      key: "plan",
      title: t("compaction.sections.plan"),
      lines: (checkpoint.plan?.steps ?? []).map(
        (step) => `${step.text} (${stepStatusLabel(t, step.status)})`,
      ),
    },
    {
      key: "pending",
      title: t("compaction.sections.pending"),
      lines: [
        ...checkpoint.pending.approvals,
        ...checkpoint.pending.questions.map((item) => `${item.text} #${item.src}`),
      ],
    },
    {
      key: "requests",
      title: t("compaction.sections.requests"),
      lines: checkpoint.requests.map((item) => `“${item.text}” #${item.src}`),
    },
    {
      key: "files",
      title: t("compaction.sections.files"),
      lines: checkpoint.files.map((file) =>
        file.adds > 0 || file.dels > 0
          ? `${file.path} +${file.adds} -${file.dels}`
          : `${file.path} (${formatList(file.roles.map((role) => t(ROLE_KEYS[role])))})`,
      ),
    },
  ].filter((section) => section.lines.length > 0);
  const workflow = checkpoint.workflow;
  if (sections.length === 0 && !workflow.branch) {
    return <p className="q-compaction-empty">{t("compaction.emptyCheckpoint")}</p>;
  }
  return (
    <div className="q-compaction-checkpoint">
      {sections.map((section) => (
        <section key={section.key} aria-label={section.title}>
          <h4>{section.title}</h4>
          <ul>
            {section.lines.map((line, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: an ordered list without ids
              <li key={`${index}:${line}`}>{line}</li>
            ))}
          </ul>
        </section>
      ))}
      {workflow.branch ? (
        <p className="q-compaction-workflow">
          {t("compaction.workflow", {
            branch: workflow.branch,
            head: workflow.head ?? "",
          })}
          {workflow.dirty ? ` · ${t("compaction.dirty")}` : ""}
          {workflow.pr ? ` · #${workflow.pr.number}` : ""}
        </p>
      ) : null}
    </div>
  );
}

export function CompactionRow({ record }: { record: CompactionRecord }) {
  const { t } = useTranslation("thread");
  const [open, setOpen] = useState(false);
  const checkpoint = record.checkpoint ?? null;
  const summary = record.native_summary ?? null;
  // The checkpoint shows first; the harness's summary waits until chosen.
  const [tab, setTab] = useState<"checkpoint" | "summary">("checkpoint");
  const shownTab = tab === "summary" && summary ? "summary" : checkpoint ? "checkpoint" : "summary";
  const expandable = checkpoint !== null || summary !== null;
  const title = compactionTitle(t, record);
  const running = record.status === "running";
  return (
    <div
      className="q-compaction"
      data-status={record.status}
      data-owner={record.owner}
      data-find-item={`compaction:${record.id}`}
    >
      <button
        type="button"
        className="q-compaction-head"
        aria-expanded={expandable ? open : undefined}
        disabled={!expandable}
        onClick={() => setOpen((value) => !value)}
      >
        <LayersIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
        <span className="q-compaction-title" role={running ? "status" : undefined}>
          {title}
        </span>
        {expandable ? (
          <ChevronRightIcon
            className={cn("q-icon s14 q-faint q-compaction-chev", open && "open")}
            strokeWidth={1.5}
            aria-hidden
          />
        ) : null}
      </button>
      {open && expandable ? (
        <div className="q-compaction-body">
          <div role="tablist" aria-label={t("compaction.tabs")} className="q-compaction-tabs">
            {checkpoint ? (
              <button
                type="button"
                role="tab"
                aria-selected={shownTab === "checkpoint"}
                onClick={() => setTab("checkpoint")}
              >
                {t("compaction.checkpointTab")}
              </button>
            ) : null}
            {summary ? (
              <button
                type="button"
                role="tab"
                aria-selected={shownTab === "summary"}
                onClick={() => setTab("summary")}
              >
                {t("compaction.summaryTab")}
              </button>
            ) : null}
          </div>
          <div role="tabpanel" className="q-compaction-panel">
            {shownTab === "summary" && summary ? (
              <pre className="q-compaction-summary">{summary.text}</pre>
            ) : checkpoint ? (
              <CheckpointList checkpoint={checkpoint} />
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}
