import "@/styles/toolRows.css";

import {
  BotIcon,
  BrainIcon,
  CheckIcon,
  ChevronRightIcon,
  CopyIcon,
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
import {
  Fragment,
  memo,
  type ReactNode,
  type UIEvent,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";

import { MemorySavedRow, memorySave } from "@/features/memory/MemorySavedRow";
import { closeRevealedRow, useRevealed } from "@/features/threadFind/store";
import type { ToolCall } from "@/gen";
import { type AnsiRun, ansiOutput } from "@/lib/ansiOutput";
import { setBounded } from "@/lib/boundedMap";
import { copyText as putOnClipboard } from "@/lib/clipboard";
import { toolStatsLabel } from "@/lib/format";
import { formatDuration } from "@/lib/i18n/durations";
import { toolFindKey } from "@/lib/threadFind";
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
 * Rows the person opened or closed, so a row the stream unmounts while it
 * scrolls out of view comes back the way it was left. Keys carry the thread
 * and turn, since harnesses reuse call ids like `call_1` across threads.
 */
const openRows = new Map<string, boolean>();

/**
 * Rows remembered at most. Far more than any screen of threads shows; the
 * oldest choice is forgotten first, and its row opens as it would at first.
 */
export const OPEN_ROWS_MAX = 2_000;

function rememberRow(key: string, open: boolean): void {
  setBounded(openRows, key, open, OPEN_ROWS_MAX);
}

/** Rows remembered; for tests. */
export function openRowCount(): number {
  return openRows.size;
}

/** Forget every remembered row. For tests. */
export function resetOpenRows() {
  openRows.clear();
}

const callKey = (scope: string, call: ToolCall) => `${scope}|call|${call.tool_call_id}`;

/**
 * A row's open state: what the person last chose, else `fallback`. Find in
 * thread also opens a row while its match is there (`hasMatch`). That is not
 * the person's choice, so it is not remembered, and closing the row closes it
 * under the match too (ADR-315).
 */
export function useOpenRow(
  key: string,
  { fallback, hasMatch = false }: { fallback?: () => boolean; hasMatch?: boolean } = {},
) {
  const [, rerender] = useReducer((count: number) => count + 1, 0);
  let open = openRows.get(key);
  if (open === undefined) {
    open = fallback?.() ?? false;
    // A row opened by its fallback stays open until the person closes it,
    // even when what made the fallback true changes later.
    if (open) rememberRow(key, true);
  }
  const chosen = open;
  const revealed = useRevealed(key, hasMatch);
  const shown = chosen || revealed;
  const toggle = () => {
    if (revealed) closeRevealedRow(key);
    // One that only find had opened was closed all along.
    if (chosen || !shown) rememberRow(key, !shown);
    rerender();
  };
  return [shown, toggle] as const;
}

function isFailed(toolCall: ToolCall): boolean {
  return toolCall.status === "failed" || toolCall.status === "denied";
}

function elapsedOf(toolCall: ToolCall): number | null {
  return toolCall.completed_at
    ? Date.parse(toolCall.completed_at) - Date.parse(toolCall.started_at)
    : null;
}

/**
 * The highlight that crosses a running row's words: a copy of them, drawn by
 * the stylesheet from `data-text`, behind a window that moves (quiet.css).
 */
function Shine({ words }: { words: Array<{ className: string; text: string }> }) {
  return (
    <span className="q-tool-shine" aria-hidden>
      <span className="q-tool-shine-words">
        {words.map((word) => (
          <span key={word.className} className={word.className} data-text={word.text} />
        ))}
      </span>
    </span>
  );
}

/** What the tool does, as a small line icon. It never moves. */
function KindIcon({ name }: { name: string }) {
  const Icon = KIND_ICON[toolKind(name)];
  return <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />;
}

/**
 * The right-hand meta: the status word when the call failed, was denied or is
 * still running, then its diff or result stats, then a slow call's time. A
 * failure always says so, even when it also has stats or took a while, but
 * quietly: as in T3, a failed call is a result the agent reads and carries on
 * from, not an error of the thread.
 */
function ToolMeta({ toolCall }: { toolCall: ToolCall }) {
  const { t } = useTranslation("thread");
  const elapsed = elapsedOf(toolCall);
  const failed = isFailed(toolCall);
  const stats = toolStatsLabel(toolCall.stats);
  const parts: ReactNode[] = [];
  if (failed || toolCall.status === "running") {
    parts.push(t(`tool.status.${toolCall.status}`));
  }
  if (stats?.kind === "diff") {
    parts.push(
      <span className="pm" key="pm">
        <span className="add">+{stats.added}</span> <span className="del">−{stats.removed}</span>
      </span>,
    );
  } else if (stats) {
    parts.push(stats.text);
  }
  // Under a second reads "0 sec", so a quick call shows no time.
  if (elapsed !== null && elapsed >= 1000) parts.push(formatDuration(elapsed));
  return (
    <span className="m q-num">
      {parts.map((part, index) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: the parts are a fixed, ordered list
        <Fragment key={index}>
          {index > 0 ? " · " : null}
          {part}
        </Fragment>
      ))}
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

/** A command's output in the colours it asked for; plain text has no elements of its own. */
function OutputRuns({ runs }: { runs: AnsiRun[] }) {
  return runs.map((run, index) => {
    const style = cn(run.hue && `q-ansi-${run.hue}`, run.bold && "q-ansi-b", run.dim && "q-ansi-d");
    return style ? (
      // biome-ignore lint/suspicious/noArrayIndexKey: runs have no identity but their place
      <span key={index} className={style}>
        {run.text}
      </span>
    ) : (
      run.text
    );
  });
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
  const { t } = useTranslation(["thread", "common"]);
  const running = toolCall.status === "running";
  const { text: output, runs } = useMemo(
    () => ansiOutput(toolCall.output ?? ""),
    [toolCall.output],
  );
  const input = inputFields(toolCall.input);
  const summary = toolSummary(toolCall);
  const follow = useFollowTail(running, output);
  const [copied, setCopied] = useState(false);
  const copyTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    },
    [],
  );
  // The row shows the name as words; when those differ, the exact name (with
  // an MCP tool's server) is what the person searches logs and settings for.
  const exactName = toolLabel(toolCall.name) !== toolCall.name;
  const copyText =
    output ||
    (input
      ? input.kind === "fields"
        ? input.fields.map(([key, value]) => `${key}: ${value}`).join("\n")
        : input.text
      : "");
  const copy = () => {
    if (!copyText) return;
    void putOnClipboard(copyText).then((done) => {
      if (!done) return;
      setCopied(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopied(false), 2000);
    });
  };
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
      {copyText ? (
        <div className="sticky top-0 float-right ms-2">
          <Tip label={copied ? t("common:copied") : t("common:copy")}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={copied ? t("common:copied") : t("common:copy")}
              onClick={copy}
            >
              {copied ? (
                <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              ) : (
                <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              )}
            </button>
          </Tip>
        </div>
      ) : null}
      {exactName ? <div className="q-tool-io-name">{toolCall.name}</div> : null}
      {/* With no input to show, the summary is the only full account of what
          the call worked on; the row may have cut it short. The row's own
          name already reads it out, so screen readers skip it here. */}
      {!input && summary ? (
        <div className="q-tool-io-sec" aria-hidden="true">
          <p className="q-tool-io-in">{summary}</p>
        </div>
      ) : null}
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
          <pre className="q-tool-io-out">{runs ? <OutputRuns runs={runs} /> : output}</pre>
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
export const ToolCard = memo(function ToolCard({
  toolCall,
  scope = "",
  reveal = false,
}: {
  toolCall: ToolCall;
  /** The thread and turn the call belongs to, so its open state is its own. */
  scope?: string;
  /** Find in thread has its current match here: opened for it. */
  reveal?: boolean;
}) {
  const [open, toggle] = useOpenRow(callKey(scope, toolCall), { hasMatch: reveal });
  const save = memorySave(toolCall);
  const rowId = useId();
  const detailId = useId();
  const failed = isFailed(toolCall);
  const summary = toolSummary(toolCall);
  const label = toolLabel(toolCall.name);
  // An agent's save to memory reads as what it did, with Undo (ADR-240).
  if (save) return <MemorySavedRow save={save} />;
  return (
    <div className="q-tool-item" data-find-item={toolFindKey(toolCall.tool_call_id)}>
      <button
        type="button"
        id={rowId}
        className="q-tool"
        data-running={toolCall.status === "running" ? "" : undefined}
        data-failed={failed ? "" : undefined}
        aria-expanded={open}
        aria-controls={open ? detailId : undefined}
        onClick={toggle}
      >
        <span className="st">
          <KindIcon name={toolCall.name} />
        </span>
        <span className="lbl">
          <span className="verb">{label}</span>
          {summary ? <span className="tgt">{summary}</span> : null}
          {toolCall.status === "running" ? (
            <Shine
              words={[
                { className: "verb", text: label },
                ...(summary ? [{ className: "tgt", text: summary }] : []),
              ]}
            />
          ) : null}
        </span>
        <ToolMeta toolCall={toolCall} />
        <ChevronRightIcon className="q-icon s14 chev" strokeWidth={1.5} aria-hidden />
      </button>
      {open ? <ToolDetail toolCall={toolCall} id={detailId} labelledBy={rowId} /> : null}
    </div>
  );
});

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

type ToolGroupProps = {
  calls: ToolCall[];
  /** The thread and turn the calls belong to, so their open state is their own. */
  scope?: string;
  /** The call find in thread is showing; its fold opens for it. */
  reveal?: string | null;
};

/**
 * Equal when the group would draw the same: the same calls, each the same
 * object (the fold replaces only a call that changed), whatever array holds
 * them, since each render of a turn gathers its runs afresh.
 */
function sameToolGroup(previous: ToolGroupProps, next: ToolGroupProps): boolean {
  if (previous.scope !== next.scope || previous.reveal !== next.reveal) return false;
  if (previous.calls === next.calls) return true;
  if (previous.calls.length !== next.calls.length) return false;
  return previous.calls.every((call, index) => call === next.calls[index]);
}

/**
 * A run of tool calls between two things the agent said.
 *
 * One call is a single line. Several fold under one summary line that says
 * how many ran, which kinds, and which one is running now, so a long turn
 * reads as its messages rather than as a wall of calls. Opening the fold
 * lists the calls; opening a call shows its input and output under it.
 * Memoised with `sameToolGroup`.
 */
export const ToolGroup = memo(function ToolGroup({
  calls,
  scope = "",
  reveal = null,
}: {
  calls: ToolCall[];
  /** The thread and turn the calls belong to, so their open state is their own. */
  scope?: string;
  /** The call find in thread is showing; its fold opens for it. */
  reveal?: string | null;
}) {
  const { t } = useTranslation("thread");
  // A lone call the person opened stays open when the next call arrives and
  // folds it: the fold starts open until the person closes it.
  const [expanded, toggle] = useOpenRow(`${scope}|group|${calls[0]?.tool_call_id ?? ""}`, {
    fallback: () =>
      calls.length > 1 && calls.some((call) => openRows.get(callKey(scope, call)) === true),
    hasMatch: calls.some((call) => call.tool_call_id === reveal),
  });
  const listId = useId();

  const only = calls.length === 1 ? calls[0] : undefined;
  if (only) {
    return (
      <div className="q-tools">
        <ToolCard toolCall={only} scope={scope} reveal={only.tool_call_id === reveal} />
      </div>
    );
  }

  let running: ToolCall | undefined;
  for (let index = calls.length - 1; index >= 0 && !running; index -= 1) {
    if (calls[index]?.status === "running") running = calls[index];
  }
  const failed = calls.filter(isFailed).length;
  const count = t("tool.calls", { count: calls.length });
  const kinds = breakdown(calls);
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
          <span className="cnt">{count}</span>
          <span className="tgt kinds">{kinds}</span>
          {running ? (
            <Shine
              words={[
                { className: "cnt", text: count },
                { className: "tgt kinds", text: kinds },
              ]}
            />
          ) : null}
        </span>
        <span className="m">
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
            <ToolCard
              key={call.tool_call_id}
              toolCall={call}
              scope={scope}
              reveal={call.tool_call_id === reveal}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}, sameToolGroup);
