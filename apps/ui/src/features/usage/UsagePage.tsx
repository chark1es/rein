import { ClockIcon, RefreshCwIcon, TagIcon, TriangleAlertIcon } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { PhoneLargeTitle, PhoneNavButton } from "@/components/shell/PhoneNav";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingAnnouncement } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type {
  LimitStatus,
  UsageBucketPoint,
  UsageGroup,
  UsageReport,
  UsageScope,
  UsageSeries,
  UsageTotals,
} from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { harnessFromKey, harnessLabel, harnessSeed } from "@/lib/entities";
import { absoluteDateTime, absoluteTime, formatCost, formatTokens } from "@/lib/format";
import { formatList, formatNumber, i18n } from "@/lib/i18n";
import { trimModelId } from "@/lib/model-id";
import { navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import { AccountLimits, AccountLimitsChecked, AccountLimitsRemoteNote } from "./AccountLimits";
import { MergeModelsDialog, type MergeTarget } from "./MergeModels";
import { HiddenModelsNote, ModelRowMenu } from "./ModelControls";
import {
  bucketLabel,
  bucketTotal,
  countdownPrecise,
  firstToken,
  formatPercent,
  formatRate,
  formatSpan,
  groupLabel,
  percent,
  seriesColor,
  tokenParts,
} from "./presentation";
import { UsageLineChart } from "./UsageLineChart";
import { UsagePricesDialog } from "./UsagePrices";
import {
  ActiveIdleSkeleton,
  BreakdownSkeleton,
  ChartSkeleton,
  LimitsSkeleton,
  ResetsSkeleton,
  StatsSkeleton,
} from "./UsageSkeletons";
import {
  type ChartMetric,
  canHideModels,
  canMergeModels,
  type GroupKey,
  getUsageState,
  hiddenModels,
  isRowHidden,
  loadAccountLimitsIfStale,
  loadPrices,
  loadUsage,
  mergedRows,
  type RunningTotals,
  refreshAccountLimits,
  refreshUsage,
  runningTotals,
  selectedThread,
  setGroupBy,
  setMetric,
  setRange,
  setScope,
  setTableView,
  setView,
  totalsValue,
  type UsageView,
  usagePageOpened,
  useUsage,
} from "./usageStore";

const RANGES = ["today", "14d", "30d", "all"] as const;

const SCOPES: UsageScope[] = ["thread", "workspace", "machine", "global"];

const GROUPS: GroupKey[] = ["harness", "model"];

const METRICS: ChartMetric[] = ["tokens", "cost"];

const VIEWS: UsageView[] = ["activity", "limits"];

function Spark({ values }: { values: number[] }) {
  if (values.length < 2) return null;
  const width = 56;
  const height = 18;
  const max = Math.max(...values);
  const min = Math.min(...values);
  const points = values
    .map((value, index) => {
      const x = (index / (values.length - 1)) * width;
      const y =
        max === min ? height / 2 : height - 2 - ((value - min) / (max - min)) * (height - 4);
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");
  return (
    <svg className="q-spark" viewBox={`0 0 ${width} ${height}`} aria-hidden>
      <polyline
        points={points}
        fill="none"
        stroke="currentColor"
        strokeWidth={1.5}
        strokeLinejoin="round"
        strokeLinecap="round"
      />
    </svg>
  );
}

function Stat({
  label,
  value,
  unit,
  detail,
  spark,
}: {
  label: string;
  value: string;
  unit?: string | undefined;
  detail: string;
  spark?: number[] | undefined;
}) {
  return (
    <div className="q-stat">
      <div className="l">
        <span>{label}</span>
      </div>
      <div className="v num">
        {value}
        {unit ? <small>{unit}</small> : null}
      </div>
      <div className="d num">
        <span className="cap" title={detail}>
          {detail}
        </span>
        {spark ? <Spark values={spark} /> : null}
      </div>
    </div>
  );
}

function ScopePicker({ compact = false }: { compact?: boolean }) {
  const { t } = useTranslation("usage");
  const scope = useUsage((state) => state.query.scope);
  const thread = useApp((state) =>
    state.ui.selectedThreadId ? state.threads[state.ui.selectedThreadId] : undefined,
  );
  // Scopes that need a thread are offered only when one is open.
  const options = SCOPES.filter((key) => key === "global" || thread).map((key) => ({
    value: key,
    label: t(`scope.${key}`),
  }));
  return (
    <ChipSelect
      label={t("scope.label")}
      value={scope}
      options={options}
      onChange={setScope}
      className={cn("w-30", compact && "ms-auto me-2 phone:h-9")}
    />
  );
}

function RangePicker({ compact = false }: { compact?: boolean }) {
  const { t } = useTranslation("usage");
  const range = useUsage((state) => state.query.range);
  return (
    <SegmentedControl
      width={compact ? "full" : "auto"}
      aria-label={t("range.label")}
      value={range}
      onValueChange={(value) => {
        if (value) setRange(value as typeof range);
      }}
    >
      {RANGES.map((key) => (
        <SegmentedControlItem key={key} value={key}>
          {t(`range.${key}`)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

/** Activity (what ran) or Limits (what is left), as T3 Code's Usage page splits them. */
function ViewSwitch({ compact = false }: { compact?: boolean }) {
  const { t } = useTranslation("usage");
  const view = useUsage((state) => state.query.view);
  return (
    <SegmentedControl
      width={compact ? "full" : "auto"}
      aria-label={t("view.label")}
      value={view}
      onValueChange={(value) => {
        if (value) setView(value as UsageView);
      }}
    >
      {VIEWS.map((key) => (
        <SegmentedControlItem key={key} value={key}>
          {t(`view.${key}`)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

/** Refreshes whichever view is showing; in Limits it asks for a fresh read of every account. */
function RefreshButton() {
  const { t } = useTranslation("usage");
  const view = useUsage((state) => state.query.view);
  // Activity is busy while its report or the hidden list it waits on is read.
  const busy = useUsage((state) =>
    state.query.view === "limits"
      ? state.accountLimitsLoading
      : state.reportLoading || state.pricesLoading,
  );
  const label = view === "limits" ? t("accountLimits.refresh") : t("refresh");
  return (
    <Tip label={label}>
      <button
        type="button"
        className="q-btn secondary"
        aria-label={label}
        aria-busy={busy || undefined}
        onClick={view === "limits" ? refreshAccountLimits : refreshUsage}
      >
        <RefreshCwIcon
          className={cn("q-icon s14", busy && "q-spin")}
          strokeWidth={1.5}
          aria-hidden
        />
      </button>
    </Tip>
  );
}

function GroupPicker() {
  const { t } = useTranslation("usage");
  const groupBy = useUsage((state) => state.query.groupBy);
  return (
    <SegmentedControl
      aria-label={t("groupBy.label")}
      value={groupBy}
      onValueChange={(value) => {
        if (value) setGroupBy(value as typeof groupBy);
      }}
    >
      {GROUPS.map((key) => (
        <SegmentedControlItem key={key} value={key}>
          {t(`groupBy.${key}`)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

function MetricPicker() {
  const { t } = useTranslation("usage");
  const metric = useUsage((state) => state.query.metric);
  return (
    <SegmentedControl
      aria-label={t("metric.label")}
      value={metric}
      onValueChange={(value) => {
        if (value) setMetric(value as typeof metric);
      }}
    >
      {METRICS.map((key) => (
        <SegmentedControlItem key={key} value={key}>
          {t(`metric.${key}`)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

function Legend({ report }: { report: UsageReport }) {
  const label = (key: string) => groupLabel(key, report.series_group_by);
  return (
    <div className="q-legend">
      {report.series.map((series: UsageSeries, index) => {
        const total = series.points.reduce(
          (sum, point) => sum + point.totals.input_tokens + point.totals.output_tokens,
          0,
        );
        return (
          <span key={series.key}>
            <i style={{ background: seriesColor(series.key, index) }} />
            {label(series.key)} <b className="num">{formatTokens(total)}</b>
          </span>
        );
      })}
    </div>
  );
}

function SeriesTable({ report, metric }: { report: UsageReport; metric: ChartMetric }) {
  const { t } = useTranslation("usage");
  const cell = (point: UsageBucketPoint | undefined): string => {
    if (!point) return metric === "cost" ? "—" : formatNumber(0);
    return metric === "cost"
      ? formatCost(point.totals.cost_micros)
      : formatTokens(point.totals.input_tokens + point.totals.output_tokens);
  };
  return (
    <table className="q-tbl">
      <thead>
        <tr>
          <th>{report.bucket === "hour" ? t("chart.hour") : t("chart.day")}</th>
          {report.series.map((series) => (
            <th key={series.key} className="r">
              {groupLabel(series.key, report.series_group_by)}
            </th>
          ))}
          <th className="r">{t("chart.total")}</th>
        </tr>
      </thead>
      <tbody>
        {report.buckets.map((point, index) => {
          // The bucket's whole total: a hidden model still counts in it.
          const rowTotal = bucketTotal(point, metric);
          return (
            <tr key={point.start} className="hov">
              <td>{bucketLabel(point, report.bucket)}</td>
              {report.series.map((series) => (
                <td key={series.key} className="r num">
                  {cell(series.points[index])}
                </td>
              ))}
              <td className="r num">
                {metric === "cost" ? formatCost(rowTotal * 1_000_000) : formatTokens(rowTotal)}
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

/** The name cell of a breakdown row: who or what, and its share of the total. */
function GroupName({
  groupKey,
  groupBy,
  share,
  color,
  custom,
  members = null,
}: {
  groupKey: string;
  groupBy: GroupKey;
  share: number;
  color: string;
  custom: boolean;
  /** The models merged into this row, when it is a merged row. */
  members?: readonly string[] | null;
}) {
  const { t } = useTranslation("usage");
  const harness = groupBy === "harness" ? harnessFromKey(groupKey) : null;
  return (
    <span className="q-usage-name">
      <span className="q-cell-id">
        {harness ? (
          <EntityAvatar
            seed={harnessSeed("usage", harness)}
            kind="harness"
            label={harnessLabel(harness)}
            size={14}
          />
        ) : null}
        <span
          className={cn("q-usage-key", groupBy === "model" && "q-mono")}
          title={members ? formatList(members, "unit") : groupKey}
        >
          {groupLabel(groupKey, groupBy)}
        </span>
        {members ? (
          <span className="q-usage-count" title={formatList(members, "unit")}>
            <span aria-hidden>·</span> {t("merge.count", { count: members.length })}
          </span>
        ) : null}
        {custom ? <span className="q-usage-tag">{t("breakdown.customPrice")}</span> : null}
      </span>
      {/* The share of the chart's metric, in the series colour the chart uses. */}
      <span className="q-usage-share" aria-hidden>
        <i style={{ width: `${Math.max(share, share > 0 ? 1 : 0)}%`, background: color }} />
      </span>
    </span>
  );
}

function Breakdown({
  report,
  onEditPrices,
  phone = false,
}: {
  report: UsageReport;
  /** Opens the price editor, for one model when a row names it. */
  onEditPrices: ((model: string | null) => void) | null;
  /** The phone layout titles the group itself, so only the action remains here. */
  phone?: boolean;
}) {
  const { t } = useTranslation("usage");
  // The grouping of the report on screen, not the one asked for: while a
  // switch to "By model" loads, harness rows never get model actions.
  const groupBy: GroupKey = report.group_by === "model" ? "model" : "harness";
  const metric = useUsage((state) => state.query.metric);
  const prices = useUsage((state) => state.prices);
  const overrides = prices?.overrides;
  const hidden = useHiddenModels();
  const canHide = canHideModels(prices);
  const canMerge = canMergeModels(prices);
  const byModel = groupBy === "model";
  // Rows the daemon merged, as the report itself says: the members a row's
  // numbers hold, even when the prices were read before a merge elsewhere.
  const merged = useMemo(
    () => (byModel ? mergedRows(report.merged) : new Map<string, string[]>()),
    [byModel, report.merged],
  );
  // The client these rows were read through: their actions and the merge
  // dialog act only through it.
  const generation = useUsage((state) => state.reportGeneration);
  const [merging, setMerging] = useState<{
    target: MergeTarget;
    mode: "merge" | "rename";
  } | null>(null);
  // What the merge dialog offers: every model the daemon listed, and any row
  // of this report that is a model of its own (one that ran after the prices
  // were read). Merged rows come from the report's own merges.
  const mergeModels = useMemo(() => {
    if (!byModel) return [];
    const ids = new Set((prices?.models ?? []).map((entry) => entry.model));
    for (const group of report.groups) {
      if (!merged.has(group.key)) ids.add(group.key);
    }
    return [...ids];
  }, [byModel, prices, report.groups, merged]);
  // The ids with ledger rows (trimmed), as the daemon counts them: the ones
  // its rules join to a row named after them. Every row of this report ran.
  const ranModels = useMemo(() => {
    const ids = new Set(
      (prices?.models ?? [])
        .filter((entry) => entry.ran === true)
        .map((entry) => trimModelId(entry.model)),
    );
    for (const group of report.groups) {
      if (!merged.has(group.key)) ids.add(trimModelId(group.key));
    }
    return ids;
  }, [prices, report.groups, merged]);
  // Any model the ledger names can be priced, including one first seen after
  // the prices were read; "unknown" stands for rows with no model at all,
  // which no price would match.
  const priceable = (key: string) => key !== "unknown";
  // Largest first by what the chart shows, so the table reads as its legend;
  // each row takes its series' colour from the series the chart draws.
  const order = new Map(
    visibleReport(report, hidden).series.map((series, index) => [series.key, index]),
  );
  const sorted = [...report.groups].sort(
    (a, b) =>
      totalsValue(b.totals, metric) - totalsValue(a.totals, metric) || a.key.localeCompare(b.key),
  );
  // Shares stay of the whole: a hidden model still counts in the totals.
  const whole = sorted.reduce((sum, group) => sum + totalsValue(group.totals, metric), 0);
  const groups = byModel
    ? sorted.filter((group) => !isRowHidden(group.key, merged.get(group.key), hidden))
    : sorted;
  // A row menu when any row can have one: its price, or whether it is listed.
  // A row offers a price change only to a device that may make one; the
  // header's Prices button still opens the editor to read them.
  const editRow = prices?.editable ? onEditPrices : null;
  const menus = byModel && (editRow !== null || canHide || canMerge);
  const openMerge = canMerge
    ? (row: string) =>
        setMerging({ target: { row, members: merged.get(row) ?? null }, mode: "merge" })
    : null;
  const openRename = canMerge
    ? (row: string) =>
        setMerging({ target: { row, members: merged.get(row) ?? null }, mode: "rename" })
    : null;
  return (
    <div className="q-sec">
      <div className={cn("q-sec-h", phone && "justify-end")}>
        {phone ? null : <h2>{t(`breakdown.title.${groupBy}`)}</h2>}
        {phone ? null : <span className="aside">{t("breakdown.aside")}</span>}
        {onEditPrices ? (
          <button
            type="button"
            className="q-btn ghost q-inline-end"
            style={{ height: 24 }}
            onClick={() => onEditPrices(null)}
          >
            <TagIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("prices.open")}
          </button>
        ) : null}
      </div>
      {groups.length === 0 ? (
        sorted.length === 0 ? (
          <p className="q-faint" style={{ margin: 0, fontSize: 13 }}>
            {t("breakdown.empty")}
          </p>
        ) : null
      ) : (
        <table className={cn("q-tbl q-usage-tbl", menus && "has-menu")}>
          <thead>
            <tr>
              <th>{t(`breakdown.${groupBy}`)}</th>
              <th className="r">{t("breakdown.tokens")}</th>
              <th className="r">{t("breakdown.cost")}</th>
              <th className="r opt">{t("breakdown.tps")}</th>
              <th className="r opt">{t("breakdown.ttft")}</th>
              <th className="r">{t("breakdown.runs")}</th>
              <th className="r opt">{t("breakdown.active")}</th>
              {menus ? (
                <th className="q-usage-act">
                  <span className="sr-only">{t("rowMenu.column")}</span>
                </th>
              ) : null}
            </tr>
          </thead>
          <tbody>
            {groups.map((group: UsageGroup, index) => {
              const members = merged.get(group.key) ?? null;
              // A merged row says so when any of its models has a custom price.
              const custom =
                byModel &&
                overrides !== undefined &&
                (members ?? [group.key]).some((model) => Object.hasOwn(overrides, model));
              return (
                <tr key={group.key} className="hov">
                  <td>
                    <GroupName
                      groupKey={group.key}
                      groupBy={groupBy}
                      share={whole > 0 ? (totalsValue(group.totals, metric) / whole) * 100 : 0}
                      color={seriesColor(group.key, order.get(group.key) ?? index)}
                      custom={custom}
                      members={members}
                    />
                  </td>
                  <td className="r num" data-label={t("breakdown.tokens")}>
                    {formatTokens(group.totals.input_tokens + group.totals.output_tokens)}
                  </td>
                  <td className="r num" data-label={t("breakdown.cost")}>
                    {groupBy === "model" && editRow && priceable(group.key) ? (
                      <button
                        type="button"
                        className={cn("q-usage-cost", group.totals.cost_micros <= 0 && "q-faint")}
                        aria-label={
                          members
                            ? t("merge.pricesFor", { row: group.key })
                            : t("prices.editFor", { model: group.key })
                        }
                        title={
                          members
                            ? t("merge.pricesFor", { row: group.key })
                            : t("prices.editFor", { model: group.key })
                        }
                        // Prices stay per model, so a merged row opens them all.
                        onClick={() => editRow(members ? null : group.key)}
                      >
                        {formatCost(group.totals.cost_micros)}
                      </button>
                    ) : (
                      <span className={cn(group.totals.cost_micros <= 0 && "q-faint")}>
                        {formatCost(group.totals.cost_micros)}
                      </span>
                    )}
                  </td>
                  <td className="r num sub opt" data-label={t("breakdown.tps")}>
                    {formatRate(group.totals.tps)}
                  </td>
                  <td className="r num sub opt" data-label={t("breakdown.ttft")}>
                    {firstToken(group.totals.ttft_ms)}
                  </td>
                  <td className="r num sub" data-label={t("breakdown.runs")}>
                    {formatNumber(group.totals.turns)}
                  </td>
                  <td className="r num sub opt" data-label={t("breakdown.active")}>
                    {formatSpan(group.totals.active_ms)}
                  </td>
                  {menus ? (
                    <td className="q-usage-act">
                      {priceable(group.key) ? (
                        <ModelRowMenu
                          model={group.key}
                          members={members}
                          overrides={overrides}
                          onEditPrice={editRow}
                          canHide={canHide}
                          onMerge={openMerge}
                          onRename={openRename}
                          generation={generation}
                        />
                      ) : null}
                    </td>
                  ) : null}
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      {byModel ? <HiddenModelsNote hidden={[...hidden].sort()} canShow={canHide} /> : null}
      <MergeModelsDialog
        open={merging !== null}
        target={merging?.target ?? null}
        mode={merging?.mode ?? "merge"}
        models={mergeModels}
        ran={ranModels}
        merged={report.merged}
        generation={generation}
        onOpenChange={(open) => {
          if (!open) setMerging(null);
        }}
      />
    </div>
  );
}

/** Hidden models as the page shows them: confirmed, with changes on their way. */
function useHiddenModels(): ReadonlySet<string> {
  const prices = useUsage((state) => state.prices);
  const pending = useUsage((state) => state.hiddenPending);
  return useMemo(() => hiddenModels(prices, pending), [prices, pending]);
}

/**
 * The report as the chart draws it: a series per hidden model is left out
 * when the chart is split by model, and a merged row's series only when every
 * model in it is hidden. Totals keep them. Series colours follow this
 * report's order, so the chart, its legend and the table agree.
 */
export function visibleReport(report: UsageReport, hidden: ReadonlySet<string>): UsageReport {
  if (report.series_group_by !== "model" || hidden.size === 0) return report;
  const merged = mergedRows(report.merged);
  return {
    ...report,
    series: report.series.filter(
      (series) => !isRowHidden(series.key, merged.get(series.key), hidden),
    ),
  };
}

function useVisibleReport(report: UsageReport | null): UsageReport | null {
  const hidden = useHiddenModels();
  return useMemo(() => (report ? visibleReport(report, hidden) : null), [report, hidden]);
}

/**
 * Names the window a limit covers when its message does, else who reported it.
 * The provider's message is English; only the window it names is reworded.
 */
function limitWindow(limit: LimitStatus): string {
  const hours = limit.message?.match(/(\d+)[- ]hour/i);
  if (hours?.[1]) return i18n.t("usage:limits.window.hours", { count: Number(hours[1]) });
  const named = limit.message?.match(/\b(weekly|daily|monthly)\b/i)?.[1]?.toLowerCase();
  if (named === "weekly" || named === "daily" || named === "monthly") {
    return i18n.t(`usage:limits.window.${named}`);
  }
  return i18n.t(`usage:limits.source.${limit.source}`);
}

function LimitRow({ limit }: { limit: LimitStatus }) {
  const { t } = useTranslation("usage");
  const now = useNow(1_000);
  const thread = useApp((state) => (limit.thread_id ? state.threads[limit.thread_id] : undefined));
  const consumed = limit.limit > 0 ? percent(limit.consumed, limit.limit) : 0;
  const label =
    limit.limit > 0
      ? consumed >= 100
        ? t("limits.limitedAt", { percent: formatPercent(consumed) })
        : t("limits.used", { percent: formatPercent(consumed) })
      : t("limits.limited");
  const tone = consumed >= 100 ? "danger" : consumed >= 75 ? "warn" : "";
  const harness = limit.harness ?? thread?.harness ?? "claude_code";
  const host = thread?.host ?? limit.account ?? "rein";
  return (
    <div className="q-li" style={{ display: "block", padding: "10px 0" }}>
      <div className="flex justify-between mb-1.5">
        <span className="inline-flex items-center gap-1">
          <EntityAvatar
            seed={harnessSeed(host, harness)}
            kind="harness"
            label={harness}
            size={12}
          />
          {harnessLabel(harness)} · {limit.account ?? limit.provider ?? t("limits.account")}
          <span className="q-faint">{limitWindow(limit)}</span>
        </span>
        <span
          className={cn("num", tone ? `q-${tone}` : "")}
          style={{ fontSize: 12, fontWeight: 500 }}
        >
          {label}
        </span>
      </div>
      {/* No meter: account meters above show what is left, so a used-fill bar here would read backwards. */}
      <div className="q-faint num" style={{ fontSize: 12 }}>
        {limit.reset_at
          ? Date.parse(limit.reset_at) <= now
            ? t("limits.resetsNow")
            : t("limits.resets", {
                time: absoluteTime(limit.reset_at),
                countdown: countdownPrecise(limit.reset_at, now),
              })
          : (limit.message ?? t("limits.noReset"))}
      </div>
    </div>
  );
}

function LimitsPanel() {
  const { t } = useTranslation("usage");
  const limits = useUsage((state) => state.limits);
  const loading = useUsage((state) => state.limitsLoading);
  const error = useUsage((state) => state.limitsError);
  if (loading && !limits) return <LimitsSkeleton />;
  if (error && !limits) {
    return (
      <p className="q-faint" style={{ fontSize: 12, margin: 0 }}>
        {t("limits.unavailable", { detail: error.hint ?? error.message })}
      </p>
    );
  }
  if (!limits || limits.limits.length === 0) {
    return (
      <p className="q-faint" style={{ fontSize: 12, margin: 0 }}>
        {t("limits.none")}
      </p>
    );
  }
  return (
    <div className="q-list">
      {limits.limits.slice(0, 6).map((limit) => (
        <LimitRow key={`${limit.thread_id ?? limit.account}:${limit.observed_at}`} limit={limit} />
      ))}
    </div>
  );
}

function ResetHistory() {
  const { t } = useTranslation("usage");
  const resets = useUsage((state) => state.resets);
  const loading = useUsage((state) => state.resetsLoading);
  if (loading && !resets) return <ResetsSkeleton />;
  if (!resets || resets.history.length === 0) return null;
  return (
    <div className="q-sec mt-6">
      <div className="q-sec-h">
        <h2>{t("resets.title")}</h2>
        <span className="aside">{t("resets.aside")}</span>
      </div>
      <table className="q-tbl">
        <thead>
          <tr>
            <th>{t("resets.observed")}</th>
            <th>{t("resets.harness")}</th>
            <th>{t("resets.account")}</th>
            <th>{t("resets.reset")}</th>
            <th>{t("resets.source")}</th>
          </tr>
        </thead>
        <tbody>
          {resets.history.slice(0, 10).map((item) => (
            <tr key={`${item.observed_at}:${item.account ?? ""}`} className="hov">
              <td className="num">{absoluteDateTime(item.observed_at)}</td>
              <td>{item.harness ? harnessLabel(item.harness) : "—"}</td>
              <td>{item.account ?? item.provider ?? "—"}</td>
              <td className="num">
                {item.reset_at ? absoluteDateTime(item.reset_at) : t("resets.unknown")}
              </td>
              <td className="q-faint">{t(`resets.sourceName.${item.source}`)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/**
 * Turns still running, from their live ticks.
 *
 * The ledger gets a turn's row only when it ends, so without this the page
 * stood still for as long as a turn ran.
 */
function useRunning(report: UsageReport | null): RunningTotals {
  const threads = useApp((state) => state.threads);
  const live = useUsage((state) => state.live);
  return useMemo(
    () =>
      report ? runningTotals(threads, live, report) : { input: 0, output: 0, cost: 0, count: 0 },
    [threads, live, report],
  );
}

function Stats({ report, phone = false }: { report: UsageReport | null; phone?: boolean }) {
  const { t } = useTranslation("usage");
  const running = useRunning(report);
  const marginBottom = phone ? 0 : 32;
  if (!report) return <StatsSkeleton phone={phone} />;
  const totals = report.totals;
  const spark = (pick: (point: UsageTotals) => number) =>
    report.buckets.map((point) => pick(point.totals));
  const activeRatio = percent(totals.active_ms, totals.active_ms + totals.idle_ms);
  const tokenTotal = tokenParts(
    totals.input_tokens + totals.output_tokens + running.input + running.output,
  );
  const costTotal = totals.cost_micros + running.cost;
  return (
    <div className="q-stats" style={{ marginBottom }}>
      <Stat
        label={t("stats.tokens")}
        value={tokenTotal.value}
        unit={tokenTotal.unit}
        detail={
          running.count > 0
            ? t("stats.running", { count: running.count })
            : t("stats.tokensIn", { tokens: formatTokens(totals.input_tokens) })
        }
        spark={spark((point) => point.input_tokens + point.output_tokens)}
      />
      <Stat
        label={t("stats.cost")}
        value={formatCost(costTotal)}
        detail={t("stats.estimate")}
        spark={spark((point) => point.cost_micros / 1_000_000)}
      />
      <Stat
        label={t("stats.throughput")}
        value={formatRate(totals.tps)}
        unit={totals.tps > 0 ? t("stats.tokPerSec") : undefined}
        detail={t("stats.turns", { count: totals.turns })}
        spark={spark((point) => point.tps)}
      />
      <Stat
        label={t("stats.firstToken")}
        value={firstToken(totals.ttft_ms)}
        detail={t("stats.mean")}
        spark={spark((point) => point.ttft_ms)}
      />
      {phone ? null : (
        <Stat
          label={t("stats.active")}
          value={formatSpan(totals.active_ms)}
          detail={t("stats.activeShare", { percent: formatPercent(activeRatio) })}
        />
      )}
      {phone ? null : (
        <Stat
          label={t("stats.runtime")}
          value={formatSpan(totals.runtime_ms)}
          detail={t("stats.wallTime")}
          spark={spark((point) => point.wall_ms)}
        />
      )}
    </div>
  );
}

function ActiveIdle({ report }: { report: UsageReport }) {
  const { t } = useTranslation("usage");
  const active = report.totals.active_ms;
  const idle = report.totals.idle_ms;
  const activeWidth = percent(active, active + idle);
  return (
    <div className="q-sec" style={{ margin: 0 }}>
      <div className="q-sec-h">
        <h2>{t("activeIdle.title")}</h2>
      </div>
      <div className="q-split mt-1.5 mx-0 mb-2.5">
        <i style={{ flex: Math.max(activeWidth, 1), background: "var(--fg-2)" }} />
        <i style={{ flex: Math.max(100 - activeWidth, 1), background: "var(--fill-2)" }} />
      </div>
      <div className="num flex justify-between text-xs">
        <span>
          <b className="font-medium">{formatSpan(active)}</b>{" "}
          <span className="q-muted">
            {t("activeIdle.active", { percent: formatPercent(activeWidth) })}
          </span>
        </span>
        <span className="q-muted">{t("activeIdle.idle", { duration: formatSpan(idle) })}</span>
      </div>
      <p className="q-faint" style={{ fontSize: 12, margin: "10px 0 0", lineHeight: "17px" }}>
        {t("activeIdle.note")}
      </p>
    </div>
  );
}

function openResumeSettings(): void {
  navigate({ kind: "placeholder", surface: "settings", path: "/settings/resume" });
}

/** Limits a turn actually ran into, newest first, then when each one reset. */
function LimitHits() {
  const { t } = useTranslation("usage");
  return (
    <>
      <section className="q-sec mt-12" aria-labelledby="q-limit-hits">
        <div className="q-sec-h">
          <h2 id="q-limit-hits">{t("limits.title")}</h2>
          <button type="button" className="q-link text-xs" onClick={openResumeSettings}>
            {t("limits.settings")}
          </button>
        </div>
        <LimitsPanel />
      </section>
      <ResetHistory />
    </>
  );
}

/**
 * Says, to assistive tech only, that the Activity view is still being read:
 * its placeholders are hidden from it. Kept outside the placeholders so the
 * status is announced when it changes.
 */
function LoadingStatus({ loading }: { loading: boolean }) {
  const { t } = useTranslation("usage");
  // Named after the same 180 ms the placeholders wait, so a fast answer
  // announces nothing (LoadingAnnouncement).
  return loading ? <LoadingAnnouncement label={t("loadingStatus")} /> : null;
}

function OfflineNote() {
  const { t } = useTranslation(["usage", "common"]);
  const status = useApp((state) => state.connection.status);
  if (status === "online") return null;
  return (
    <div className="q-resume mb-5">
      <span className="q-warn">
        <TriangleAlertIcon className="q-icon s20" strokeWidth={1.5} aria-hidden />
      </span>
      <div className="flex-1">
        <div className="font-semibold">{t("offline.title")}</div>
        <div className="q-muted mt-0.5 text-sm">{t(`offline.${status}`)}</div>
      </div>
      <button type="button" className="q-btn secondary" onClick={refreshUsage}>
        <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden /> {t("common:retry")}
      </button>
    </div>
  );
}

function EmptyOrError({
  report,
  phone = false,
  waiting = false,
}: {
  report: UsageReport | null;
  phone?: boolean;
  /** The report is here but which models are hidden is not known yet. */
  waiting?: boolean;
}) {
  const { t } = useTranslation(["usage", "common"]);
  const loading = useUsage((state) => state.reportLoading);
  const error = useUsage((state) => state.reportError);
  // Before the first read (still connecting) the chart is drawn as a placeholder too.
  const connecting = useApp((state) => state.connection.status !== "online");
  // A read that failed while placeholders wait on it (the first read, or a
  // grouping switch whose report never came) says so instead of loading forever.
  if (error && !loading && (!report || waiting)) {
    return (
      <div className="q-empty" style={{ padding: "28px 0" }}>
        <p className="m-0">{error.message}</p>
        <p className="q-faint" style={{ margin: "4px 0 12px" }}>
          {error.hint ?? t("error.hint")}
        </p>
        <button type="button" className="q-btn secondary" onClick={() => void loadUsage()}>
          {t("common:tryAgain")}
        </button>
      </div>
    );
  }
  if (waiting || (!report && (loading || connecting))) return <ChartSkeleton phone={phone} />;
  return null;
}

/** Every model in the chart is hidden: say so instead of drawing an empty plot. */
function AllHidden() {
  const { t } = useTranslation("usage");
  return (
    <p className="q-empty q-faint" style={{ padding: "28px 0", margin: 0 }}>
      {t("chart.allHidden")}
    </p>
  );
}

export function UsagePage() {
  const { t } = useTranslation("usage");
  const isPhone = useIsPhone();
  const view = useUsage((state) => state.query.view);
  const connection = useApp((state) => state.connection.status);
  const report = useUsage((state) => state.report);
  const reportLoading = useUsage((state) => state.reportLoading);
  const reportError = useUsage((state) => state.reportError);
  // The first read has not answered: the layout is drawn as placeholders.
  const firstLoad = !report && !reportError && (reportLoading || connection !== "online");
  const tableView = useUsage((state) => state.query.tableView);
  const metric = useUsage((state) => state.query.metric);
  const groupBy = useUsage((state) => state.query.groupBy);
  const prices = useUsage((state) => state.prices);
  const pricesLoading = useUsage((state) => state.pricesLoading);
  const pricesError = useUsage((state) => state.pricesError);
  // Which models are hidden is known once the prices are read, or cannot be
  // (an older daemon, a failed read). Until then a view split by model
  // waits on placeholders, so a hidden model never flashes in and out.
  const visibilityKnown = prices !== null || pricesError !== null;
  // A grouping switch shows placeholders until its report lands, and a view
  // split by model waits for the hidden list.
  const regrouping = report !== null && report.group_by !== groupBy;
  const waiting = report !== null && (regrouping || (groupBy === "model" && !visibilityKnown));
  const visible = useVisibleReport(report);
  const shown = waiting ? null : visible;
  const allHidden =
    shown !== null && shown.series.length === 0 && report !== null && report.series.length > 0;
  const scope = useUsage((state) => state.query.scope);
  const scopeId = useUsage((state) => state.query.scopeId);
  const thread = useApp((state) =>
    state.ui.selectedThreadId ? state.threads[state.ui.selectedThreadId] : undefined,
  );
  const threadHostName = useApp((state) =>
    thread ? (state.hosts[thread.host]?.name ?? thread.host) : "",
  );
  const accountLimitsLoading = useUsage((state) => state.accountLimitsLoading);
  const pricesUnsupported = useUsage((state) => state.pricesUnsupported);
  // The price editor, and the model it was opened for.
  const [pricing, setPricing] = useState<{ model: string | null } | null>(null);
  const editPrices = pricesUnsupported ? null : (model: string | null) => setPricing({ model });
  const pricesDialog = (
    <UsagePricesDialog
      open={pricing !== null}
      initialModel={pricing?.model ?? null}
      onOpenChange={(open) => {
        if (!open) setPricing(null);
      }}
    />
  );

  // A direct link mounts the page before the handshake finishes; asking then
  // would surface a spurious "not connected" error, so wait for online.
  useEffect(() => {
    if (connection === "online") startPage();
  }, [connection]);

  useEffect(() => usagePageOpened(), []);

  // The report answered and no prices read is under way or done (a machine
  // switch forgot them): ask, so a view split by model does not wait forever.
  useEffect(() => {
    if (connection === "online" && report && prices === null && !pricesLoading && !pricesError) {
      void loadPrices();
    }
  }, [connection, report, prices, pricesLoading, pricesError]);

  useEffect(() => {
    if (scope === "global") return;
    const expected =
      scope === "thread"
        ? thread?.thread_id
        : scope === "workspace"
          ? thread?.workspace_path
          : thread?.host;
    if (!thread || expected !== scopeId) {
      if (thread) setScope(scope);
      else setScope("global");
    }
  }, [scope, scopeId, thread]);

  const limits = view === "limits";
  const context = thread
    ? scope === "workspace"
      ? thread.workspace_path
      : scope === "machine"
        ? threadHostName
        : thread.title
    : t("allThreads");

  if (isPhone) {
    return (
      <main className="q-main" aria-label={t("title")}>
        <PhoneLargeTitle
          title={t("title")}
          actions={
            limits ? (
              <PhoneNavButton label={t("accountLimits.refresh")} onClick={refreshAccountLimits}>
                <RefreshCwIcon
                  className={cn("q-icon s22", accountLimitsLoading && "q-spin")}
                  strokeWidth={1.5}
                  aria-hidden
                />
              </PhoneNavButton>
            ) : (
              <ScopePicker compact />
            )
          }
        />
        <div className="q-ph-body">
          <div className="px-4 pb-2.5">
            <ViewSwitch compact />
          </div>
          {limits ? null : (
            <div className="px-4 pb-2.5">
              <RangePicker compact />
            </div>
          )}
          {limits ? <AccountLimitsRemoteNote phone /> : null}
          <OfflineNote />
          {limits ? null : <LoadingStatus loading={firstLoad || waiting} />}
          {limits ? (
            <>
              <AccountLimits phone />
              <div className="q-ph-gh">{t("limits.title")}</div>
              <div className="q-ph-group pt-1 px-4 pb-2.5">
                <LimitsPanel />
              </div>
            </>
          ) : (
            <>
              <div className="q-ph-group">
                <Stats report={report} phone />
              </div>
              <div className="q-ph-group py-3 px-4">
                <div className="mb-2.5 flex items-center justify-between gap-2">
                  <GroupPicker />
                  <MetricPicker />
                </div>
                {shown && allHidden ? <AllHidden /> : null}
                {shown && !allHidden ? <UsageLineChart report={shown} metric={metric} /> : null}
                {shown && !allHidden ? <Legend report={shown} /> : null}
                {!shown ? <EmptyOrError report={report} waiting={waiting} phone /> : null}
              </div>
              <div className="q-ph-gh">{t(`breakdown.title.${groupBy}`)}</div>
              <div className="q-ph-group pt-1 px-4 pb-3">
                {firstLoad || waiting ? (
                  <BreakdownSkeleton phone menu={groupBy === "model"} />
                ) : (
                  <Breakdown report={report ?? emptyReport()} onEditPrices={editPrices} phone />
                )}
              </div>
            </>
          )}
        </div>
        {pricesDialog}
      </main>
    );
  }

  return (
    <main className="q-main" aria-label={t("title")}>
      <header className="q-page-head">
        <h1>{t("title")}</h1>
        <span className="grow" />
        {limits ? null : <ScopePicker />}
        {limits ? null : <RangePicker />}
        <ViewSwitch />
        <RefreshButton />
      </header>

      <div className="q-page">
        <div className="q-wrap">
          <p className="q-faint" style={{ fontSize: 12, margin: "-8px 0 16px", minHeight: 16 }}>
            {limits ? <AccountLimitsChecked /> : context}
          </p>
          <OfflineNote />
          {limits ? null : <LoadingStatus loading={firstLoad || waiting} />}
          {limits ? (
            <>
              <AccountLimits />
              <LimitHits />
            </>
          ) : (
            <>
              <Stats report={report} />

              <div
                style={{
                  display: "grid",
                  gridTemplateColumns: "1fr 300px",
                  gap: 40,
                  marginBottom: 36,
                }}
              >
                <div className="q-sec" style={{ margin: 0 }}>
                  <div className="q-sec-h">
                    <h2>
                      {t(
                        `chart.title.${metric}.${report?.bucket === "hour" ? "hour" : "day"}.${groupBy}`,
                      )}
                    </h2>
                    <button
                      type="button"
                      className="q-btn ghost q-inline-end"
                      style={{ height: 24 }}
                      onClick={() => setTableView(!tableView)}
                    >
                      {tableView ? t("chart.viewChart") : t("chart.viewTable")}
                    </button>
                  </div>
                  <div className="flex gap-2 items-center flex-wrap mb-2.5">
                    <GroupPicker />
                    <MetricPicker />
                  </div>
                  {/* The table keeps its day and total columns with every model hidden. */}
                  {shown && allHidden && !tableView ? <AllHidden /> : null}
                  {shown && (!allHidden || tableView) ? (
                    <>
                      {allHidden ? null : <Legend report={shown} />}
                      {tableView ? (
                        <SeriesTable report={shown} metric={metric} />
                      ) : (
                        <UsageLineChart report={shown} metric={metric} />
                      )}
                    </>
                  ) : null}
                  <EmptyOrError report={report} waiting={waiting} />
                </div>

                {report ? (
                  <ActiveIdle report={report} />
                ) : firstLoad ? (
                  <ActiveIdleSkeleton />
                ) : null}
              </div>

              {report && !waiting ? (
                <Breakdown report={report} onEditPrices={editPrices} />
              ) : firstLoad || waiting ? (
                <BreakdownSkeleton menu={groupBy === "model"} />
              ) : null}
              <p className="q-usage-foot-note q-faint">
                <ClockIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                <span>{t("footnote")}</span>
              </p>
            </>
          )}
        </div>
      </div>
      {pricesDialog}
    </main>
  );
}

function startPage(): void {
  if (getUsageState().query.scope !== "global" && !selectedThread()) setScope("global");
  // Also reads which models have a custom price or are hidden; an older
  // daemon says it keeps none and the editor is not offered.
  refreshUsage();
  if (getUsageState().query.view === "limits") loadAccountLimitsIfStale();
}

function emptyReport(): UsageReport {
  return {
    scope: "global",
    scope_id: null,
    range: { since: null, until: null },
    group_by: "harness",
    bucket: null,
    series_group_by: null,
    totals: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cached_creation_tokens: 0,
      cost_micros: 0,
      ttft_ms: 0,
      tps: 0,
      wall_ms: 0,
      generation_ms: 0,
      active_ms: 0,
      idle_ms: 0,
      runtime_ms: 0,
      turns: 0,
    },
    buckets: [],
    series: [],
    groups: [],
  };
}
