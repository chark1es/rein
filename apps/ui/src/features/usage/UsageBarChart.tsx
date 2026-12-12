import { type KeyboardEvent, type PointerEvent, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { UsageBucketPoint, UsageReport } from "@/gen";
import { formatCost, formatTokens } from "@/lib/format";
import { formatList } from "@/lib/i18n";

import { axisMoney, bucketLabel, bucketTotal, groupLabel, seriesColor } from "./presentation";
import type { ChartMetric } from "./usageStore";

const VIEW_WIDTH = 960;
const VIEW_HEIGHT = 260;
const PLOT_TOP = 8;
const TICK_COUNT = 4;

type Point = { x: number; y: number };

/** One series' value at a bucket: tokens (input + output) or dollars. */
export function seriesValue(point: UsageBucketPoint | undefined, metric: ChartMetric): number {
  if (!point) return 0;
  return metric === "cost" ? point.totals.cost_micros / 1_000_000 : bucketTotal(point, metric);
}

/** An axis that ends on a round step: about `count` steps of 1, 2 or 5 × 10ⁿ. */
export function niceScale(peak: number, count = TICK_COUNT): { max: number; ticks: number[] } {
  if (!(peak > 0)) return { max: 0, ticks: [0] };
  const raw = peak / count;
  const magnitude = 10 ** Math.floor(Math.log10(raw));
  const normalized = raw / magnitude;
  const step = (normalized > 5 ? 10 : normalized > 2 ? 5 : normalized > 1 ? 2 : 1) * magnitude;
  const max = Math.ceil(peak / step) * step;
  const ticks: number[] = [];
  for (let value = 0; value <= max + step * 1e-6; value += step) ticks.push(value);
  return { max, ticks };
}

/** The bucket nearest a pointer `fraction` (0–1) of the way across the plot. */
export function nearestIndex(fraction: number, count: number): number {
  if (count <= 1) return 0;
  return Math.min(count - 1, Math.max(0, Math.floor(fraction * count)));
}

/** Scale the bars to the sum of the visible series at each time. */
export function stackTotals(series: readonly { values: number[] }[], count: number): number[] {
  return Array.from({ length: count }, (_, at) =>
    series.reduce((sum, entry) => sum + (entry.values[at] ?? 0), 0),
  );
}

export function UsageBarChart({ report, metric }: { report: UsageReport; metric: ChartMetric }) {
  const { t } = useTranslation("usage");
  const plot = useRef<HTMLDivElement | null>(null);
  const tip = useRef<HTMLDivElement | null>(null);
  const [active, setActive] = useState<number | null>(null);
  const [pointer, setPointer] = useState<Point | null>(null);
  const [tipAt, setTipAt] = useState<Point>({ x: 0, y: 0 });

  const count = report.buckets.length;
  const name = (key: string) => groupLabel(key, report.series_group_by);
  const format = (value: number) =>
    metric === "cost" ? formatCost(value * 1_000_000) : formatTokens(value);
  const series = report.series.map((entry, index) => {
    const values = report.buckets.map((_, at) => seriesValue(entry.points[at], metric));
    return {
      key: entry.key,
      name: name(entry.key),
      color: seriesColor(entry.key, index),
      values,
      total: values.reduce((sum, value) => sum + value, 0),
    };
  });
  const totals = stackTotals(series, count);
  const scale = niceScale(Math.max(0, ...totals));
  const toY = (value: number) =>
    scale.max === 0 ? VIEW_HEIGHT : VIEW_HEIGHT - (value / scale.max) * (VIEW_HEIGHT - PLOT_TOP);
  const labels = report.buckets.map((point) => bucketLabel(point, report.bucket));
  // Keep the largest contributor on a common baseline.
  const drawn = [...series].sort((a, b) => b.total - a.total);

  // The readout follows the pointer and stays inside the plot.
  useLayoutEffect(() => {
    const box = plot.current;
    const card = tip.current;
    if (!box || !card || active === null) return;
    const gap = 12;
    const width = box.clientWidth;
    const height = box.clientHeight;
    const at = pointer ?? { x: ((active + 0.5) / count) * width, y: 0 };
    const left =
      at.x + gap + card.offsetWidth <= width ? at.x + gap : at.x - gap - card.offsetWidth;
    const top =
      at.y + gap + card.offsetHeight <= height ? at.y + gap : at.y - gap - card.offsetHeight;
    setTipAt({
      x: Math.min(Math.max(0, left), Math.max(0, width - card.offsetWidth)),
      y: Math.min(Math.max(0, top), Math.max(0, height - card.offsetHeight)),
    });
  }, [active, pointer, count]);

  if (count === 0) {
    return (
      <div className="q-empty" style={{ padding: "28px 0" }}>
        <p className="m-0">{t("chart.empty")}</p>
      </div>
    );
  }

  const onMove = (event: PointerEvent<HTMLDivElement>) => {
    const bounds = event.currentTarget.getBoundingClientRect();
    if (bounds.width === 0) return;
    const x = Math.min(bounds.width, Math.max(0, event.clientX - bounds.left));
    const y = Math.min(bounds.height, Math.max(0, event.clientY - bounds.top));
    setPointer({ x, y });
    setActive(nearestIndex(x / bounds.width, count));
  };
  const onKey = (event: KeyboardEvent<HTMLDivElement>) => {
    const current = at;
    if (event.key === "ArrowLeft") setActive(Math.max(0, current - 1));
    else if (event.key === "ArrowRight") setActive(Math.min(count - 1, current + 1));
    else if (event.key === "Home") setActive(0);
    else if (event.key === "End") setActive(count - 1);
    else if (event.key === "Escape") setActive(null);
    else return;
    setPointer(null);
    event.preventDefault();
  };

  const at = Math.min(active ?? count - 1, count - 1);
  // The bucket's whole total: a series left out (a hidden model) still counts.
  const total = seriesValue(report.buckets[at], metric);
  const drawnSum = totals[at] ?? 0;
  const showTotal = series.length > 1 || Math.abs(total - drawnSum) > 1e-9;
  const valueText = t("chart.pointReadout", {
    label: labels[at] ?? "",
    values: formatList(
      series.map((entry) =>
        t("chart.pointValue", { name: entry.name, value: format(entry.values[at] ?? 0) }),
      ),
      "unit",
      "short",
    ),
  });
  const middle = Math.floor(count / 2);
  return (
    <div className="q-usage-chart">
      <div className="q-usage-chart-row">
        <div className="q-usage-chart-y" aria-hidden>
          {scale.ticks.map((tick) => (
            <span
              key={tick}
              className="num q-usage-chart-tick"
              style={{ top: `${(toY(tick) / VIEW_HEIGHT) * 100}%` }}
            >
              {tick === 0 ? "0" : metric === "cost" ? axisMoney(tick) : formatTokens(tick)}
            </span>
          ))}
        </div>
        <div
          ref={plot}
          className="q-usage-chart-plot"
          // Moving between bars is a slider over the buckets: the arrow keys
          // move it, and the value text reads the bucket and every series.
          role="slider"
          tabIndex={0}
          aria-label={t("chart.lineLabel")}
          aria-orientation="horizontal"
          aria-valuemin={0}
          aria-valuemax={count - 1}
          aria-valuenow={at}
          aria-valuetext={valueText}
          onPointerMove={onMove}
          onPointerLeave={() => {
            setPointer(null);
            setActive(null);
          }}
          onFocus={() => setActive((current) => current ?? count - 1)}
          onBlur={() => setActive(null)}
          onKeyDown={onKey}
        >
          <svg viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`} preserveAspectRatio="none" aria-hidden>
            {scale.ticks.map((tick) => (
              <line
                key={tick}
                x1={0}
                x2={VIEW_WIDTH}
                y1={toY(tick)}
                y2={toY(tick)}
                stroke="var(--line)"
                strokeWidth={1}
                vectorEffect="non-scaling-stroke"
              />
            ))}
          </svg>
          <div className="q-usage-bars" aria-hidden>
            {totals.map((sum, index) => (
              <div
                key={report.buckets[index]?.start ?? index}
                className="q-usage-bucket"
                data-active={(active !== null && index === at) || undefined}
              >
                {sum > 0 ? (
                  <div
                    className="q-usage-bar"
                    style={{ height: `${(100 * (VIEW_HEIGHT - toY(sum))) / VIEW_HEIGHT}%` }}
                  >
                    {drawn.map((entry) => (
                      <div
                        key={entry.key}
                        style={{
                          flexGrow: (entry.values[index] ?? 0) / sum,
                          background: entry.color,
                        }}
                      />
                    ))}
                  </div>
                ) : null}
              </div>
            ))}
          </div>
          {active === null ? null : (
            <div
              ref={tip}
              className="q-tip q-usage-chart-tip"
              style={{ left: tipAt.x, top: tipAt.y }}
            >
              <div className="q-faint num" style={{ marginBottom: 4 }}>
                {labels[at]}
              </div>
              {series.map((entry) => (
                <div className="r" key={entry.key}>
                  <span className="q-line-key-name">
                    <i className="q-line-key" style={{ background: entry.color }} />
                    {entry.name}
                  </span>
                  <span className="num">{format(entry.values[at] ?? 0)}</span>
                </div>
              ))}
              {showTotal ? (
                <div className="r q-usage-chart-total">
                  <span className="q-muted">{t("chart.total")}</span>
                  <b className="num">{format(total)}</b>
                </div>
              ) : null}
            </div>
          )}
        </div>
      </div>
      <div className="q-usage-chart-x num" aria-hidden>
        <span>{labels[0]}</span>
        <span>{count > 2 ? labels[middle] : ""}</span>
        <span>{count > 1 ? labels[count - 1] : ""}</span>
      </div>
    </div>
  );
}
