import {
  BotIcon,
  BrainIcon,
  ChevronRightIcon,
  EyeIcon,
  GlobeIcon,
  ListTodoIcon,
  type LucideIcon,
  PlugIcon,
  SearchIcon,
  SquarePenIcon,
  TerminalIcon,
  WrenchIcon,
} from "lucide-react";
import { type UIEvent, useId, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ToolCall } from "@/gen";
import { toolStatsLabel } from "@/lib/format";
import { formatDuration } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { inputFields, type ToolKind, toolKind, toolLabel, toolSummary } from "./toolPresentation";

const KIND_ICON: Record<ToolKind, LucideIcon> = {
  run: TerminalIcon,
  read: EyeIcon,
  edit: SquarePenIcon,
  search: SearchIcon,
  web: GlobeIcon,
  agent: BotIcon,
  plan: ListTodoIcon,
  think: BrainIcon,
  mcp: PlugIcon,
  other: WrenchIcon,
};

/**
 * Rows the person opened, so a row the stream unmounts while it scrolls out
 * of view comes back the way it was left.
 */
const openRows = new Set<string>();

function useOpenRow(key: string) {
  const [open, setOpen] = useState(() => openRows.has(key));
  const toggle = () => {
    const next = !open;
    if (next) openRows.add(key);
    else openRows.delete(key);
    setOpen(next);
  };
  return [open, toggle] as const;
}

function isFailed(toolCall: ToolCall): boolean {
  return toolCall.status === "failed" || toolCall.status === "denied";
}

function elapsedOf(toolCall: ToolCall): number | null {
  return toolCall.completed_at
    ? Date.parse(toolCall.completed_at) - Date.parse(toolCall.started_at)
    : null;
}

/** What the tool does, as a small line icon. It never moves. */
function KindIcon({ name }: { name: string }) {
  const Icon = KIND_ICON[toolKind(name)];
  return <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />;
}

/** The right-hand meta: diff or result stats, a slow call's time, or a status word. */
function ToolMeta({ toolCall }: { toolCall: ToolCall }) {
  const { t } = useTranslation("thread");
  const elapsed = elapsedOf(toolCall);
  const failed = isFailed(toolCall);
  const stats = toolStatsLabel(toolCall.stats);
  const slow = elapsed !== null && elapsed >= 1000;
  return (
    <span className={cn("m q-num", failed && "q-danger")}>
      {stats?.kind === "diff" ? (
        <span className="pm">
          <span className="add">+{stats.added}</span> <span className="del">−{stats.removed}</span>
        </span>
      ) : stats ? (
        stats.text
      ) : null}
      {stats && slow ? " · " : null}
      {slow
        ? formatDuration(elapsed)
        : !stats && elapsed !== null && !failed
          ? ""
          : !stats
            ? t(`tool.status.${toolCall.status}`)
            : null}
    </span>
  );
}

/** Output still arriving stays scrolled to its newest line unless the reader scrolled up. */
function useFollowTail(active: boolean, content: string) {
  const ref = useRef<HTMLElement>(null);
  const atEnd = useRef(true);
  // biome-ignore lint/correctness/useExhaustiveDependencies: re-pin whenever the output grows
  useLayoutEffect(() => {
    const element = ref.current;
    if (active && element && atEnd.current) element.scrollTop = element.scrollHeight;
  }, [active, content]);
  const onScroll = (event: UIEvent<HTMLElement>) => {
    const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
    atEnd.current = scrollHeight - scrollTop - clientHeight <= 4;
  };
  return { ref, onScroll };
}

/** A call's input and output, in one bounded well under its row. */
function ToolDetail({
  toolCall,
  id,
  labelledBy,
}: {
  toolCall: ToolCall;
  id: string;
  labelledBy: string;
}) {
  const { t } = useTranslation("thread");
  const running = toolCall.status === "running";
  const output = toolCall.output ?? "";
  const input = inputFields(toolCall.input);
  const follow = useFollowTail(running, output);
  // The row shows the name as words; when those differ, the exact name (with
  // an MCP tool's server) is what the person searches logs and settings for.
  const exactName = toolLabel(toolCall.name) !== toolCall.name;
  return (
    <section
      ref={follow.ref}
      onScroll={follow.onScroll}
      className="q-tool-detail"
      id={id}
      aria-labelledby={labelledBy}
      // biome-ignore lint/a11y/noNoninteractiveTabindex: a scrolling well must be reachable by keyboard; WebKit does not focus scrollers on its own
      tabIndex={0}
    >
      {exactName ? <div className="q-tool-io-name">{toolCall.name}</div> : null}
      {input ? (
        <div className="q-tool-io-sec">
          <span className="sr-only">{t("tool.input")}</span>
          {input.kind === "fields" ? (
            <dl className="q-tool-io-in">
              {input.fields.map(([key, value]) => (
                <div key={key}>
                  <dt>{key}</dt>
                  <dd>{value}</dd>
                </div>
              ))}
            </dl>
          ) : (
            <pre className="q-tool-io-in">{input.text}</pre>
          )}
        </div>
      ) : null}
      <div className="q-tool-io-sec">
        <span className="sr-only">{t("tool.output")}</span>
        {output ? (
          <pre className="q-tool-io-out">{output}</pre>
        ) : (
          <p className="q-tool-io-out q-tool-io-none">
            {running ? t("tool.noOutput") : t("tool.noOutputDone")}
          </p>
        )}
      </div>
    </section>
  );
}

/**
 * One call as a single quiet line: what kind of tool, its name as words, what
 * it worked on, and what came of it. Opening it shows the input and output
 * underneath, in place. A running call's words carry a slow sweep; the
 * agent's orb belongs to the agent alone.
 */
export function ToolCard({ toolCall }: { toolCall: ToolCall }) {
  const [open, toggle] = useOpenRow(`call:${toolCall.tool_call_id}`);
  const rowId = useId();
  const detailId = useId();
  const failed = isFailed(toolCall);
  const summary = toolSummary(toolCall);
  return (
    <div className="q-tool-item">
      <button
        type="button"
        id={rowId}
        className="q-tool"
        data-running={toolCall.status === "running" ? "" : undefined}
        aria-expanded={open}
        aria-controls={open ? detailId : undefined}
        onClick={toggle}
      >
        <span className={cn("st", failed && "q-danger")}>
          <KindIcon name={toolCall.name} />
        </span>
        <span className="lbl">
          <span className="verb">{toolLabel(toolCall.name)}</span>
          {summary ? <span className="tgt">{summary}</span> : null}
        </span>
        <ToolMeta toolCall={toolCall} />
        <ChevronRightIcon className="q-icon s14 chev" strokeWidth={1.5} aria-hidden />
      </button>
      {open ? <ToolDetail toolCall={toolCall} id={detailId} labelledBy={rowId} /> : null}
    </div>
  );
}

/** "Read 5 · Bash 4 · Edit 3 · +2": what a folded run of calls did, most used first. */
function breakdown(calls: ToolCall[]): string {
  const counts = new Map<string, number>();
  for (const call of calls) {
    const label = toolLabel(call.name);
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
  const sorted = [...counts.entries()].sort((a, b) => b[1] - a[1]);
  const shown = sorted
    .slice(0, 3)
    .map(([label, count]) => (count > 1 ? `${label} ${count}` : label));
  const rest = sorted.length - shown.length;
  return rest > 0 ? `${shown.join(" · ")} · +${rest}` : shown.join(" · ");
}

/** The tool a fold mostly ran, for the icon its summary line leads with. */
function mostUsed(calls: ToolCall[]): string {
  const counts = new Map<ToolKind, { count: number; name: string }>();
  for (const call of calls) {
    const kind = toolKind(call.name);
    const seen = counts.get(kind);
    counts.set(kind, { count: (seen?.count ?? 0) + 1, name: seen?.name ?? call.name });
  }
  return [...counts.values()].sort((a, b) => b.count - a.count)[0]?.name ?? "";
}

/**
 * A run of tool calls between two things the agent said.
 *
 * One call is a single line. Several fold under one summary line that says
 * how many ran, which kinds, and which one is running now, so a long turn
 * reads as its messages rather than as a wall of calls. Opening the fold
 * lists the calls; opening a call shows its input and output under it.
 */
export function ToolGroup({ calls }: { calls: ToolCall[] }) {
  const { t } = useTranslation("thread");
  const [expanded, toggle] = useOpenRow(`group:${calls[0]?.tool_call_id ?? ""}`);
  const listId = useId();

  const only = calls.length === 1 ? calls[0] : undefined;
  if (only) {
    return (
      <div className="q-tools">
        <ToolCard toolCall={only} />
      </div>
    );
  }

  const running = [...calls].reverse().find((call) => call.status === "running");
  const failed = calls.filter(isFailed).length;
  return (
    <div className="q-tools">
      <button
        type="button"
        className="q-tool q-tool-group"
        data-running={running ? "" : undefined}
        aria-expanded={expanded}
        aria-controls={expanded ? listId : undefined}
        onClick={toggle}
      >
        <span className="st">
          <KindIcon name={running?.name ?? mostUsed(calls)} />
        </span>
        <span className="lbl">
          <span className="cnt">{t("tool.calls", { count: calls.length })}</span>
          <span className="tgt kinds">{breakdown(calls)}</span>
        </span>
        <span className={cn("m", failed > 0 && "q-danger")}>
          {running
            ? t("tool.runningNow", { tool: toolLabel(running.name) })
            : failed > 0
              ? t("tool.failedCount", { count: failed })
              : null}
        </span>
        <ChevronRightIcon className="q-icon s14 chev" strokeWidth={1.5} aria-hidden />
      </button>
      {expanded ? (
        <div className="q-tool-list" id={listId}>
          {calls.map((call) => (
            <ToolCard key={call.tool_call_id} toolCall={call} />
          ))}
        </div>
      ) : null}
    </div>
  );
}
