import type { CSSProperties } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import { useIsPhone } from "@/hooks/use-media-query";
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

/**
 * The quiet footer under the composer: the thread's totals so far, and how
 * full its context is.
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
 * it worth flagging; a few estimated tokens on a long thread are not. A stat
 * with nothing measured yet is left out rather than shown as a dash.
 */
export function UsageFooter({ threadId }: { threadId: string }) {
  const summary = useApp((state) => state.threads[threadId]);
  const tick = useUsage((state) => state.live[threadId]);
  const isPhone = useIsPhone();
  const { t } = useTranslation("usage");

  if (!summary) return null;
  const done = summary.usage;
  const running = summary.active_turn_id;
  const live = tick && running && (tick.run_id === null || tick.run_id === running) ? tick : null;
  const turn = live?.usage;

  const total =
    done.input_tokens + done.output_tokens + (turn ? turn.input_tokens + turn.output_tokens : 0);
  const cost = done.cost_micros + (turn?.cost_micros ?? 0);
  // A running turn shows its own rate and first-token time, never the last
  // turn's: before its first token there is none to show yet.
  const tps = running ? live?.tps : done.tps;
  const ttft = running ? live?.ttft_ms : summary.ttft_ms;
  const active = done.duration_ms + (live?.elapsed_ms ?? 0);
  const estimatedTokens = live?.estimated_tokens ?? 0;
  const estimated = isMeaningfulEstimate(estimatedTokens, total);
  const context = contextFill(
    live?.context_tokens ?? summary.context_tokens,
    live?.context_window ?? summary.context_window,
  );
  const rate = formatRate(tps);
  const firstTokenTime = firstToken(ttft ?? 0);

  return (
    <div className="q-usage-foot q-num">
      {estimated ? (
        <Tip
          label={t("footer.estimatedHint", { tokens: formatTokens(estimatedTokens) })}
          type="description"
          side="top"
        >
          <span
            // biome-ignore lint/a11y/noNoninteractiveTabindex: the hint needs a keyboard path
            tabIndex={0}
          >
            {t("footer.tokensEstimated", { tokens: formatTokens(total) })}
          </span>
        </Tip>
      ) : (
        <span>{t("footer.tokens", { tokens: formatTokens(total) })}</span>
      )}
      {cost > 0 ? <span>{t("footer.cost", { cost: formatCost(cost) })}</span> : null}
      {rate !== "—" ? <span>{t("footer.rate", { rate })}</span> : null}
      {!isPhone && firstTokenTime !== "—" ? (
        <span>{t("footer.ttft", { time: firstTokenTime })}</span>
      ) : null}
      {isPhone ? null : <span>{t("footer.active", { duration: formatSpan(active) })}</span>}
      {isPhone ? null : <span className="grow" />}
      {context ? <ContextMeter context={context} /> : null}
    </div>
  );
}

/** An estimate worth a "~": at least one token in twenty of the total. */
const ESTIMATE_SHARE = 0.05;

export function isMeaningfulEstimate(estimated: number, total: number): boolean {
  return estimated > 0 && total > 0 && estimated >= total * ESTIMATE_SHARE;
}

/**
 * The context meter, as T3 Code draws it: a label, a hairline that fills,
 * and the tokens held against the window. Without a window it shows only
 * the tokens. The tooltip spells out the exact counts.
 */
function ContextMeter({ context }: { context: ContextFill }) {
  const { t } = useTranslation("usage");
  const tone = contextTone(context.percent);
  const used = formatTokens(context.used);
  const value =
    context.window === null
      ? used
      : t("footer.contextOf", { used, window: formatTokens(context.window) });
  const detail =
    context.window === null || context.percent === null
      ? t("footer.contextTokensHint", { used: formatNumber(context.used) })
      : t("footer.contextHint", {
          percent: formatPercent(context.percent),
          used: formatNumber(context.used),
          window: formatNumber(context.window),
        });
  return (
    <Tip label={detail} type="description" side="top">
      <span
        className="q-ctxmeter"
        data-tone={tone || undefined}
        data-percent={context.percent ?? undefined}
        // biome-ignore lint/a11y/noNoninteractiveTabindex: the exact counts need a keyboard path
        tabIndex={0}
      >
        <span className="lbl">{t("footer.context")}</span>
        {context.percent !== null ? (
          <span className="q-ctxbar" aria-hidden>
            <i style={{ "--ctx-fill": `${context.percent}%` } as CSSProperties} />
          </span>
        ) : null}
        <span>{value}</span>
      </span>
    </Tip>
  );
}
