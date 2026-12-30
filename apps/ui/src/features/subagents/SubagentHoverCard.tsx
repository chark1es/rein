import "@/styles/subagents.css";

import { BotIcon, CheckIcon, CircleDashedIcon, CircleXIcon } from "lucide-react";
import type * as React from "react";
import { useTranslation } from "react-i18next";

import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { HarnessKind } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { formatTokens } from "@/lib/format";
import { cn } from "@/lib/utils";

import { elapsedLabel, rowStatusLabel, type SubagentRow } from "./subagentRows";
import { useNow } from "./subagentStore";

/** The most of a task or report a hover card shows. */
const EXCERPT_CHARS = 280;

function excerpt(text: string | null | undefined): string | null {
  const flat = text?.replace(/\s+/g, " ").trim();
  if (!flat) return null;
  return flat.length > EXCERPT_CHARS ? `${flat.slice(0, EXCERPT_CHARS - 1)}…` : flat;
}

/** What the card says about one subagent, whichever kind it is. */
export function hoverFacts(row: SubagentRow, harness: HarnessKind) {
  if (row.source.kind === "native") {
    const subagent = row.source.subagent;
    return {
      task: excerpt(subagent.prompt),
      harness: subagent.harness ?? harness,
      tokens: subagent.tokens,
      toolUses: subagent.tool_uses,
      activity: row.active ? (subagent.activity ?? null) : null,
      report: row.active ? null : excerpt(subagent.summary),
    };
  }
  const view = row.source.view;
  return {
    // The card's heading is the task already, unless the child has a title.
    task: view.launch?.title ? excerpt(view.task) : null,
    harness: view.harness,
    tokens: view.progress.tokens,
    toolUses: 0,
    activity: row.active ? (view.progress.current ?? null) : null,
    report: row.active ? null : excerpt(view.result?.error ?? view.result?.text ?? null),
  };
}

function Content({ row, harness }: { row: SubagentRow; harness: HarnessKind }) {
  const { t } = useTranslation("thread");
  const now = useNow(row.active);
  const facts = hoverFacts(row, harness);
  const failed = row.status === "failed";
  const StatusIcon = row.active ? CircleDashedIcon : failed ? CircleXIcon : CheckIcon;
  const usage = [
    facts.toolUses > 0 ? t("subagents.native.toolUses", { count: facts.toolUses }) : null,
    facts.tokens > 0 ? t("subagents.tokens", { tokens: formatTokens(facts.tokens) }) : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <div className="q-sub-hc" data-subagent-hover>
      <div className="q-sub-hc-t" dir="auto">
        {row.title}
      </div>
      <div className="q-sub-hc-r">
        <BotIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
        <span className="q-mono q-sub-hc-m">
          {[row.model, harnessLabel(facts.harness)].filter(Boolean).join(" · ")}
        </span>
      </div>
      <div className="q-sub-hc-r">
        <span
          className={cn("q-sub-hc-st", row.active ? "q-accent" : failed ? "q-danger" : "q-faint")}
        >
          <StatusIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
          {rowStatusLabel(row)}
        </span>
        <span className="q-sub-hc-gap" />
        <span className="q-num q-faint">{elapsedLabel(row, now)}</span>
      </div>
      {usage ? <div className="q-sub-hc-r q-faint q-num">{usage}</div> : null}
      {facts.activity ? (
        <div className="q-sub-hc-x">
          <span className="q-faint">{t("subagents.hover.now")}</span> {facts.activity}
        </div>
      ) : null}
      {facts.task ? (
        <div className="q-sub-hc-x">
          <span className="q-faint">{t("subagents.native.task")}</span> {facts.task}
        </div>
      ) : null}
      {facts.report ? (
        <div className="q-sub-hc-x">
          <span className="q-faint">{t("subagents.native.report")}</span> {facts.report}
        </div>
      ) : null}
    </div>
  );
}

/**
 * A subagent's details on hover or keyboard focus, as T3 Code's
 * `SubagentTooltipContent` shows them (ADR-156): its task, model, status,
 * elapsed time, tokens, what it is doing now and its report.
 */
export function SubagentHoverCard({
  row,
  harness,
  children,
}: {
  row: SubagentRow;
  harness: HarnessKind;
  children: React.ReactElement;
}) {
  return (
    <Tooltip type="description">
      <TooltipTrigger render={children} />
      <TooltipContent side="left" align="start" className="q-sub-hc-pop">
        <Content row={row} harness={harness} />
      </TooltipContent>
    </Tooltip>
  );
}
