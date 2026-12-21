import { type CSSProperties, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip, Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { formatCost, formatTokens } from "@/lib/format";
import { formatNumber } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";

import {
  type ContextFill,
  contextFill,
  contextTone,
  firstToken,
  formatPercent,
  formatRate,
  formatSpan,
} from "./presentation";
import { useUsage } from "./usageStore";

/** What the footer under the composer shows for one thread. */
export type ThreadUsage = {
  total: number;
  /** Tokens counted from the streamed reply, worth a "~" on the total. */
  estimatedTokens: number;
  estimated: boolean;
  cost: number;
  /** "—" when nothing has measured a rate yet. */
  rate: string;
  /** "—" when the running turn has no first token yet. */
  firstTokenTime: string;
  active: number;
  context: ContextFill | null;
};

/**
 * The thread's totals so far, and how full its context is.
 *
 * The summary holds every finished turn; a live tick holds only the turn
 * running now. While a turn runs the two are added, so the numbers move
 * without dropping what earlier turns spent. A tick from a turn that already
 * ended is ignored: its counters are in the summary by then.
 *
 * A harness that counts a request only when it ends (Claude Code, and
 * Antigravity for the whole turn) has its streamed text counted meanwhile;
 * the tick says how many tokens that is, and the exact counters replace them
 * as they arrive. The total reads "~" only while the estimate is a share of
 * it worth flagging; a few estimated tokens on a long thread are not.
 */
export function useThreadUsage(threadId: string): ThreadUsage | null {
  const summary = useApp((state) => state.threads[threadId]);
  const tick = useUsage((state) => state.live[threadId]);
  if (!summary) return null;
  const done = summary.usage;
  const running = summary.active_turn_id;
  const live = tick && running && (tick.run_id === null || tick.run_id === running) ? tick : null;
  const turn = live?.usage;

  const total =
    done.input_tokens + done.output_tokens + (turn ? turn.input_tokens + turn.output_tokens : 0);
  // A running turn shows its own rate and first-token time, never the last
  // turn's: before its first token there is none to show yet.
  const tps = running ? live?.tps : done.tps;
  const ttft = running ? live?.ttft_ms : summary.ttft_ms;
  const estimatedTokens = live?.estimated_tokens ?? 0;
  return {
    total,
    estimatedTokens,
    estimated: isMeaningfulEstimate(estimatedTokens, total),
    cost: done.cost_micros + (turn?.cost_micros ?? 0),
    rate: formatRate(tps),
    firstTokenTime: firstToken(ttft ?? 0),
    active: done.duration_ms + (live?.elapsed_ms ?? 0),
    context: contextFill(
      live?.context_tokens ?? summary.context_tokens,
      live?.context_window ?? summary.context_window,
      summary.harness,
    ),
  };
}

/**
 * The phone's footer under the composer: the stats, then the context meter
 * at the far edge, on one line.
 */
export function UsageFooter({ threadId }: { threadId: string }) {
  const usage = useThreadUsage(threadId);
  if (!usage) return null;
  return (
    <div className="q-usage-foot q-num">
      <UsageStats usage={usage} />
      {usage.context ? <ContextMeter context={usage.context} /> : null}
    </div>
  );
}

/** An estimate worth a "~": at least one token in twenty of the total. */
const ESTIMATE_SHARE = 0.05;

export function isMeaningfulEstimate(estimated: number, total: number): boolean {
  return estimated > 0 && total > 0 && estimated >= total * ESTIMATE_SHARE;
}

/**
 * The stats on one line: tokens, cost, rate, active time and time to first
 * token. A stat with nothing measured yet is left out rather than shown as a
 * dash.
 *
 * The stats take only the row's free space and never wrap: a stat that does
 * not fit drops below the line, out of sight (quiet.css `.q-foot-stats`).
 * So the order here is the order they give way, from the end: first-token
 * time first, then active time, rate and cost; the tokens always stay. The
 * tooltip lists every stat, so one that gave way is a hover, a focus or (on
 * a touch screen, which has no hover) a tap away.
 */
export function UsageStats({ usage }: { usage: ThreadUsage }) {
  const { t } = useTranslation("usage");
  // Mounted only while open: the stats are already on the page, once.
  const [open, setOpen] = useState(false);
  const tokens = usage.estimated
    ? t("footer.tokensEstimated", { tokens: formatTokens(usage.total) })
    : t("footer.tokens", { tokens: formatTokens(usage.total) });
  // The rest, in the order they stay: the last gives way first.
  const rest: { key: string; text: string }[] = [];
  if (usage.cost > 0) {
    rest.push({ key: "cost", text: t("footer.cost", { cost: formatCost(usage.cost) }) });
  }
  if (usage.rate !== "—") {
    rest.push({ key: "rate", text: t("footer.rate", { rate: usage.rate }) });
  }
  rest.push({
    key: "active",
    text: t("footer.active", { duration: formatSpan(usage.active) }),
  });
  if (usage.firstTokenTime !== "—") {
    rest.push({ key: "ttft", text: t("footer.ttft", { time: usage.firstTokenTime }) });
  }
  const detail = (
    <span className="q-foot-tip">
      <span>{tokens}</span>
      {rest.map((stat) => (
        <span key={stat.key}>{stat.text}</span>
      ))}
      {usage.estimated ? (
        <span className="hint">
          {t("footer.estimatedHint", { tokens: formatTokens(usage.estimatedTokens) })}
        </span>
      ) : null}
    </span>
  );
  return (
    <Tooltip type="description" toggleable onOpenChange={setOpen}>
      <TooltipTrigger render={<button type="button" className="q-foot-stats q-num" />}>
        <span data-stat="tokens">{tokens}</span>
        <span className="more">
          {rest.map((stat) => (
            <span key={stat.key} data-stat={stat.key}>
              {stat.text}
            </span>
          ))}
        </span>
      </TooltipTrigger>
      {open ? (
        <TooltipContent side="top" align="start">
          {detail}
        </TooltipContent>
      ) : null}
    </Tooltip>
  );
}

/**
 * The context meter, as T3 Code draws it: a label, a hairline that fills,
 * and the tokens held against the window. Without a window it shows only
 * the tokens. The tooltip spells out the exact counts.
 */
export function ContextMeter({ context }: { context: ContextFill }) {
  const { t } = useTranslation("usage");
  const tone = contextTone(context.percent);
  const used = formatTokens(context.used);
  const value =
    context.window === null
      ? used
      : t("footer.contextOf", { used, window: formatTokens(context.window) });
  const counts =
    context.window === null || context.percent === null
      ? t("footer.contextTokensHint", { used: formatNumber(context.used) })
      : t("footer.contextHint", {
          percent: formatPercent(context.percent),
          used: formatNumber(context.used),
          window: formatNumber(context.window),
        });
  // Where the harness compacts by itself, when known (ADR-245).
  const compactAt = context.compactAt ?? null;
  const tick =
    compactAt !== null && context.window !== null && context.window > 0
      ? Math.min(100, Math.floor((compactAt / context.window) * 100))
      : null;
  const detail =
    compactAt === null
      ? counts
      : `${counts} · ${t("footer.compactsAt", { tokens: formatTokens(compactAt) })}`;
  return (
    <Tip label={detail} type="description" side="top">
      <span
        className="q-ctxmeter q-num"
        data-tone={tone || undefined}
        data-percent={context.percent ?? undefined}
        // biome-ignore lint/a11y/noNoninteractiveTabindex: the exact counts need a keyboard path
        tabIndex={0}
      >
        <span className="lbl">{t("footer.context")}</span>
        {context.percent !== null ? (
          <span className="q-ctxbar" aria-hidden>
            <i style={{ "--ctx-fill": `${context.percent}%` } as CSSProperties} />
            {tick !== null ? (
              <b className="q-ctxtick" style={{ "--ctx-tick": `${tick}%` } as CSSProperties} />
            ) : null}
          </span>
        ) : null}
        {/* A narrow footer keeps the hairline and the tokens held, and leaves
            the window to the tooltip: only one of the two is ever displayed.
            With no window the count is already short, and always shows. */}
        {context.window !== null ? (
          <>
            <span className="full">{value}</span>
            <span className="short">{used}</span>
          </>
        ) : (
          <span>{value}</span>
        )}
      </span>
    </Tip>
  );
}
