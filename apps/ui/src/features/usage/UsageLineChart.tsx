import { type KeyboardEvent, type PointerEvent, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { UsageBucketPoint, UsageReport } from "@/gen";
import { formatCost, formatTokens } from "@/lib/format";
import { formatList } from "@/lib/i18n";

import { axisMoney, bucketLabel, bucketTotal, groupLabel, seriesColor } from "./presentation";
import type { ChartMetric } from "./usageStore";

/**
 * The plot is drawn in a fixed view box stretched to its box (as T3 Code's
 * usage chart is); strokes keep their width with `non-scaling-stroke`.
 */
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
  return Math.min(count - 1, Math.max(0, Math.round(fraction * (count - 1))));
}

/** Monotone cubic tangents (Fritsch–Carlson): the curve never overshoots a point. */
function tangents(points: Point[]): number[] {
  const count = points.length;
  if (count < 2) return [0];
  const slopes: number[] = [];
  for (let i = 0; i < count - 1; i += 1) {
    const a = points[i] as Point;
    const b = points[i + 1] as Point;
    const dx = b.x - a.x;
    slopes.push(dx === 0 ? 0 : (b.y - a.y) / dx);
  }
  const out = Array.from({ length: count }, () => 0);
  out[0] = slopes[0] ?? 0;
  out[count - 1] = slopes[count - 2] ?? 0;
  for (let i = 1; i < count - 1; i += 1) {
    const before = slopes[i - 1] ?? 0;
    const after = slopes[i] ?? 0;
    out[i] = before * after <= 0 ? 0 : (before + after) / 2;
  }
  for (let i = 0; i < count - 1; i += 1) {
    const slope = slopes[i] ?? 0;
    if (slope === 0) {
      out[i] = 0;
      out[i + 1] = 0;
      continue;
    }
    const a = (out[i] ?? 0) / slope;
    const b = (out[i + 1] ?? 0) / slope;
    const magnitude = a * a + b * b;
    if (magnitude > 9) {
      const scale = 3 / Math.sqrt(magnitude);
      out[i] = scale * a * slope;
      out[i + 1] = scale * b * slope;
    }
  }
  return out;
}

/** A smooth path through `points`; a single point is a flat line across. */
export function curvePath(points: Point[]): string {
  const first = points[0];
  if (!first) return "";
  if (points.length === 1) return `M0,${first.y.toFixed(2)} L${VIEW_WIDTH},${first.y.toFixed(2)}`;
  const slopes = tangents(points);
  let path = `M${first.x.toFixed(2)},${first.y.toFixed(2)}`;
  for (let i = 0; i < points.length - 1; i += 1) {
    const from = points[i] as Point;
    const to = points[i + 1] as Point;
    const dx = to.x - from.x;
    const c1 = { x: from.x + dx / 3, y: from.y + ((slopes[i] ?? 0) * dx) / 3 };
    const c2 = { x: to.x - dx / 3, y: to.y - ((slopes[i + 1] ?? 0) * dx) / 3 };
    path += ` C${c1.x.toFixed(2)},${c1.y.toFixed(2)} ${c2.x.toFixed(2)},${c2.y.toFixed(2)} ${to.x.toFixed(2)},${to.y.toFixed(2)}`;
  }
  return path;
}

/**
 * Usage over time as one smooth line per harness or model, each over a faint
 * wash, on one axis (T3 Code's usage chart). Hovering shows a crosshair and a
 * readout that follows the pointer with every series and their total; the
 * arrow keys move it for keyboard readers, and the table view stays the
 * accessible alternative.
 */
export function UsageLineChart({ report, metric }: { report: UsageReport; metric: ChartMetric }) {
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
  const scale = niceScale(Math.max(0, ...series.flatMap((entry) => entry.values)));
  const toY = (value: number) =>
    scale.max === 0 ? VIEW_HEIGHT : VIEW_HEIGHT - (value / scale.max) * (VIEW_HEIGHT - PLOT_TOP);
  const stepX = count < 2 ? 0 : VIEW_WIDTH / (count - 1);
  const labels = report.buckets.map((point) => bucketLabel(point, report.bucket));
  // The biggest series is drawn first so the smaller ones stay on top.
  const drawn = [...series].sort((a, b) => b.total - a.total);

  // The readout follows the pointer and stays inside the plot.
  useLayoutEffect(() => {
    const box = plot.current;
    const card = tip.current;
    if (!box || !card || active === null) return;
    const gap = 12;
    const width = box.clientWidth;
    const height = box.clientHeight;
    const at = pointer ?? { x: count < 2 ? width / 2 : (active / (count - 1)) * width, y: 0 };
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
    const current = active ?? count - 1;
    if (event.key === "ArrowLeft") setActive(Math.max(0, current - 1));
    else if (event.key === "ArrowRight") setActive(Math.min(count - 1, current + 1));
    else if (event.key === "Home") setActive(0);
    else if (event.key === "End") setActive(count - 1);
    else if (event.key === "Escape") setActive(null);
    else return;
    setPointer(null);
    event.preventDefault();
  };

  const at = active ?? count - 1;
  // The bucket's whole total: a series left out (a hidden model) still counts.
  const total = seriesValue(report.buckets[at], metric);
  const drawnSum = series.reduce((sum, entry) => sum + (entry.values[at] ?? 0), 0);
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
  const crosshairX = count < 2 ? VIEW_WIDTH / 2 : (active ?? 0) * stepX;

  return (
    <div className="q-line-chart">
      <div className="q-line-chart-row">
        <div className="q-line-chart-y" aria-hidden>
          {scale.ticks.map((tick) => (
            <span
              key={tick}
              className="num q-line-chart-tick"
              style={{ top: `${(toY(tick) / VIEW_HEIGHT) * 100}%` }}
            >
              {tick === 0 ? "0" : metric === "cost" ? axisMoney(tick) : formatTokens(tick)}
            </span>
          ))}
        </div>
        <div
          ref={plot}
          className="q-line-chart-plot"
          // A crosshair over time is a slider over the buckets: the arrow keys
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
            {drawn.map((entry) => (
              <path
                key={`area-${entry.key}`}
                d={`${curvePath(
                  entry.values.map((value, index) => ({ x: index * stepX, y: toY(value) })),
                )} L${VIEW_WIDTH},${VIEW_HEIGHT} L0,${VIEW_HEIGHT} Z`}
                fill={entry.color}
                fillOpacity={0.12}
              />
            ))}
            {drawn.map((entry) => (
              <path
                key={`line-${entry.key}`}
                d={curvePath(
                  entry.values.map((value, index) => ({ x: index * stepX, y: toY(value) })),
                )}
                fill="none"
                stroke={entry.color}
                strokeWidth={2}
                strokeLinejoin="round"
                strokeLinecap="round"
                vectorEffect="non-scaling-stroke"
              />
            ))}
            {active === null ? null : (
              <line
                x1={crosshairX}
                x2={crosshairX}
                y1={PLOT_TOP}
                y2={VIEW_HEIGHT}
                stroke="var(--fg-3)"
                strokeWidth={1}
                vectorEffect="non-scaling-stroke"
              />
            )}
          </svg>
          {active === null ? null : (
            <div
              ref={tip}
              className="q-tip q-line-chart-tip"
              style={{ left: tipAt.x, top: tipAt.y }}
            >
              <div className="q-faint num" style={{ marginBottom: 4 }}>
                {labels[active]}
              </div>
              {series.map((entry) => (
                <div className="r" key={entry.key}>
                  <span className="q-line-key-name">
                    <i className="q-line-key" style={{ background: entry.color }} />
                    {entry.name}
                  </span>
                  <span className="num">{format(entry.values[active] ?? 0)}</span>
                </div>
              ))}
              {showTotal ? (
                <div className="r q-line-chart-total">
                  <span className="q-muted">{t("chart.total")}</span>
                  <b className="num">{format(total)}</b>
                </div>
              ) : null}
            </div>
          )}
        </div>
      </div>
      <div className="q-line-chart-x num" aria-hidden>
        <span>{labels[0]}</span>
        <span>{count > 2 ? labels[middle] : ""}</span>
        <span>{count > 1 ? labels[count - 1] : ""}</span>
      </div>
    </div>
  );
}
