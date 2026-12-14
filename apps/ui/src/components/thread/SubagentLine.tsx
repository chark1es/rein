import { CheckIcon, CircleSlashIcon, CircleXIcon } from "lucide-react";
import { lazy, Suspense } from "react";
import { useTranslation } from "react-i18next";

import { AgentGlyph } from "@/components/agent/AgentGlyph";
import {
  elapsedLabel,
  rowFromNative,
  rowStatusLabel,
  type SubagentRow,
} from "@/features/subagents/subagentRows";
import { focusSubagent, useNow } from "@/features/subagents/subagentStore";
import type { AgentState, HarnessKind } from "@/gen";
import { glyphForAgentState } from "@/lib/agent";
import { harnessLabel } from "@/lib/entities";
import { useApp } from "@/lib/store/appStore";
import type { DelegatedItem, NativeSubagentItem } from "@/lib/store/projection";
import { cn } from "@/lib/utils";

/** The hover card's code loads with the first line that shows one. */
const SubagentHoverCard = lazy(() =>
  import("@/features/subagents/SubagentHoverCard").then((module) => ({
    default: module.SubagentHoverCard,
  })),
);

function lineGlyph(status: SubagentRow["status"], agentState: AgentState) {
  switch (status) {
    case "failed":
      return <CircleXIcon className="q-icon s14 q-danger" strokeWidth={1.5} aria-hidden />;
    case "completed":
      return <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />;
    case "stopped":
      return <CircleSlashIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />;
    default:
      return <AgentGlyph glyph={glyphForAgentState(agentState)} size={14} />;
  }
}

/**
 * One subagent in the conversation, where it was launched (ADR-155): what it
 * was asked to do, how it is doing and for how long. Opening it shows the
 * subagent's row in the Subagents tab, or straight on its transcript for a
 * harness subagent (ADR-156), as T3 Code opens the child thread. A harness
 * subagent's line stands in for the `Agent` tool call that launched it, and
 * hovering it shows its details card.
 */
function Line({
  rowKey,
  title,
  status,
  statusLabel,
  agentState,
  meta,
  elapsed,
  hint,
  hover,
  transcript = false,
}: {
  rowKey: string;
  title: string;
  status: SubagentRow["status"];
  statusLabel: string;
  agentState: AgentState;
  meta: string;
  elapsed: string;
  hint: string | null;
  /** The row and harness its hover card describes. */
  hover?: { row: SubagentRow; harness: HarnessKind } | undefined;
  /** Open on the transcript rather than the row. */
  transcript?: boolean;
}) {
  const { t } = useTranslation("thread");
  const label = (
    <span className="t">
      <span className="q-faint">{t("turn.delegated")}</span> {title}
    </span>
  );
  return (
    <div
      className={cn("q-sub-row", status === "waiting" && "q-sub-row-wait")}
      title={hover ? undefined : (hint ?? undefined)}
      data-subagent-line={rowKey}
    >
      {lineGlyph(status, agentState)}
      {hover ? (
        <Suspense fallback={label}>
          <SubagentHoverCard row={hover.row} harness={hover.harness}>
            {label}
          </SubagentHoverCard>
        </Suspense>
      ) : (
        label
      )}
      <span
        className={cn("q-num", status === "waiting" ? "q-accent" : "q-faint")}
        style={{ fontSize: 12, whiteSpace: "nowrap" }}
      >
        {[statusLabel, meta, elapsed].filter(Boolean).join(" · ")}
      </span>
      <button
        type="button"
        className="q-btn ghost"
        style={{ height: 24 }}
        onClick={() => focusSubagent(rowKey, transcript)}
      >
        {t("turn.open")}
      </button>
    </div>
  );
}

/** A subagent the thread's harness ran by itself. */
export function NativeSubagentLine({
  item,
  threadId,
}: {
  item: NativeSubagentItem;
  threadId: string;
}) {
  const thread = useApp((state) => state.threads[threadId]);
  const row = rowFromNative(item.subagent, thread);
  const now = useNow(row.active);
  const subagent = item.subagent;
  return (
    <Line
      rowKey={row.key}
      title={row.title}
      status={row.status}
      statusLabel={rowStatusLabel(row)}
      agentState={row.status === "waiting" ? "awaiting_approval" : "thinking"}
      meta={subagent.model ?? (thread ? harnessLabel(thread.harness) : "")}
      elapsed={elapsedLabel(row, now)}
      hint={(row.active ? subagent.activity : subagent.summary) ?? subagent.prompt}
      hover={{ row, harness: subagent.harness ?? thread?.harness ?? "claude_code" }}
      transcript
    />
  );
}

/** A subagent rein delegated to (a child thread). */
export function DelegatedLine({ item }: { item: DelegatedItem }) {
  const { t } = useTranslation("thread");
  const status: SubagentRow["status"] =
    item.state === "awaiting_approval"
      ? "waiting"
      : item.state === "completed"
        ? "completed"
        : item.state === "failed" || item.state === "budget_exceeded"
          ? "failed"
          : item.state === "cancelled"
            ? "stopped"
            : "running";
  return (
    <Line
      rowKey={`sa:${item.subagentId}`}
      title={item.task}
      status={status}
      statusLabel={t(`subagents.state.${item.state}`)}
      agentState={item.agentState}
      meta={[harnessLabel(item.harness), item.model].filter(Boolean).join(" · ")}
      elapsed=""
      hint={null}
    />
  );
}
