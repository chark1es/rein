/**
 * The year drawn as one rein: a single strap that runs through January, turns
 * back through February, and so on down to December. It is thick on days that
 * used many tokens and a thread on days that used none.
 *
 * The same outline is drawn on the page (SVG) and in the shared picture
 * (canvas, through `Path2D`), so both show the same year.
 */

import { type DaySpan, daysInMonth, type YearReview } from "./recapData";

/** The drawing's own units; both renderers scale it as a whole. */
export const RIBBON = { width: 640, height: 384, row: 32 } as const;

/** Room at each side for the turns between months. */
const SIDE = 28;
const LEFT = SIDE;
const RIGHT = RIBBON.width - SIDE;
const TURN = RIBBON.row / 2;

/** Half the strap's thickness: a day with no turn, the least and the most used day. */
const IDLE = 0.6;
const LEAST = 1.6;
const MOST = 10.5;

/** A point on the strap's centre line. `side` is where its leading edge lies (−1 up, 1 down). */
type Point = { x: number; y: number; side: 1 | -1; half: number };
type Segment =
  | { kind: "day"; from: Point; middle: Point; to: Point }
  | { kind: "turn"; from: Point; to: Point };

/**
 * Half the thickness of one day. The square root keeps a modest day visible
 * beside one that used a hundred times as much.
 */
export function halfThickness(tokens: number, most: number): number {
  if (tokens <= 0 || most <= 0) return IDLE;
  return LEAST + Math.sqrt(Math.min(1, tokens / most)) * (MOST - LEAST);
}

function segments(review: Pick<YearReview, "year" | "days">, span: DaySpan): Segment[] {
  const most = review.days.reduce((max, day) => Math.max(max, day.tokens), 0);
  const halves = review.days.map((day) => halfThickness(day.tokens, most));
  const half = (index: number) => halves[Math.max(0, Math.min(halves.length - 1, index))] ?? IDLE;
  // Two days meet at the thickness halfway between them.
  const edge = (index: number) => (half(index - 1) + half(index)) / 2;

  const out: Segment[] = [];
  let index = 0;
  for (let month = 0; month < 12; month++) {
    const count = daysInMonth(review.year, month);
    const forward = month % 2 === 0;
    const y = RIBBON.row * (month + 0.5);
    const side = forward ? -1 : 1;
    const at = (day: number, thickness: number): Point => {
      const along = (day / count) * (RIGHT - LEFT);
      return { x: forward ? LEFT + along : RIGHT - along, y, side, half: thickness };
    };
    for (let day = 0; day < count; day++, index++) {
      if (index < span.from || index > span.to) continue;
      const to = at(day + 1, edge(index + 1));
      out.push({
        kind: "day",
        from: at(day, edge(index)),
        middle: at(day + 0.5, half(index)),
        to,
      });
      if (day === count - 1 && index < span.to && month < 11) {
        out.push({
          kind: "turn",
          from: to,
          to: { ...to, y: y + RIBBON.row, side: side === 1 ? -1 : 1 },
        });
      }
    }
  }
  return out;
}

const n = (value: number) => String(Math.round(value * 10) / 10);

/** The strap's outline over `span`, as an SVG path; empty when the span is. */
export function ribbonPath(review: Pick<YearReview, "year" | "days">, span: DaySpan): string {
  const parts = segments(review, span);
  const first = parts[0];
  if (!first) return "";
  // `edge` 1 is the leading edge, walked forwards; −1 the other one, walked back.
  const spot = (point: Point, edge: 1 | -1) =>
    `${n(point.x)} ${n(point.y + edge * point.side * point.half)}`;
  // The leading edge is outside the turns at the right and inside those at the left.
  const radius = (point: Point, edge: 1 | -1) => n(TURN - point.side * edge * point.half);

  let path = `M${spot(first.from, 1)}`;
  for (const part of parts) {
    if (part.kind === "day") {
      path += `Q${spot(part.middle, 1)} ${spot(part.to, 1)}`;
    } else {
      const r = radius(part.from, 1);
      path += `A${r} ${r} 0 0 ${part.from.side === -1 ? 1 : 0} ${spot(part.to, 1)}`;
    }
  }
  const last = parts[parts.length - 1] ?? first;
  path += `L${spot(last.to, -1)}`;
  for (const part of [...parts].reverse()) {
    if (part.kind === "day") {
      path += `Q${spot(part.middle, -1)} ${spot(part.from, -1)}`;
    } else {
      const r = radius(part.from, -1);
      path += `A${r} ${r} 0 0 ${part.from.side === -1 ? 0 : 1} ${spot(part.from, -1)}`;
    }
  }
  return `${path}Z`;
}

/** The centre line over `span`: the days of this year still to come. */
export function centrePath(review: Pick<YearReview, "year" | "days">, span: DaySpan): string {
  const parts = segments(review, span);
  const first = parts[0];
  if (!first) return "";
  let path = `M${n(first.from.x)} ${n(first.from.y)}`;
  for (const part of parts) {
    const to = `${n(part.to.x)} ${n(part.to.y)}`;
    const sweep = part.from.side === -1 ? 1 : 0;
    path += part.kind === "day" ? `L${to}` : `A${TURN} ${TURN} 0 0 ${sweep} ${to}`;
  }
  return path;
}
