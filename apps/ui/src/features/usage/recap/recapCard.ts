/**
 * The picture of the year a person can save, copy or share.
 *
 * It is drawn on this device from the totals already on screen and never
 * uploaded. What may be in it is decided in one place, `cardWords`: the year's
 * totals, the harness used most and how many computers were counted. A model
 * name or the cost is added only when the person turns it on. Computer names,
 * threads, folders, prompts and accounts are never passed in, so they cannot
 * end up in a picture by accident.
 */

import type { HarnessKind } from "@/gen";
import { harnessFromKey, harnessLabel } from "@/lib/entities";
import { formatCost, formatTokens } from "@/lib/format";
import { formatNumber, i18n } from "@/lib/i18n";

import { spanLength, type YearReview } from "./recapData";
import { monthName } from "./recapWords";
import { centrePath, RIBBON, ribbonPath } from "./ribbon";

export type CardOptions = {
  /** Name the model used most. Off until asked: a name can be a private route or alias. */
  model: boolean;
  /** Add the estimated cost. Off until asked. */
  cost: boolean;
};

export const PRIVATE_CARD: CardOptions = { model: false, cost: false };

export type CardWords = {
  headline: string;
  figures: Array<{ value: string; label: string }>;
  streak: string | null;
  lines: Array<{ label: string; value: string }>;
  /** How many computers the numbers cover, and out of how many. */
  source: string;
};

export function cardWords(
  review: YearReview,
  coverage: { counted: number; total: number },
  options: CardOptions,
): CardWords {
  const t = i18n.t.bind(i18n);
  const lines: CardWords["lines"] = [];
  const harness = review.harnesses
    .map((row) => harnessFromKey(row.key))
    .find((kind): kind is HarnessKind => kind !== null);
  if (harness) lines.push({ label: t("usage:recap.card.harness"), value: harnessLabel(harness) });
  const model = review.models[0];
  if (options.model && model) lines.push({ label: t("usage:recap.card.model"), value: model.key });
  if (options.cost && review.costMicros > 0) {
    lines.push({ label: t("usage:recap.facts.cost"), value: formatCost(review.costMicros) });
  }
  return {
    headline: t(review.soFar ? "usage:recap.year.titleSoFar" : "usage:recap.year.title", {
      count: review.turns,
      year: String(review.year),
    }),
    figures: [
      { value: formatTokens(review.tokens), label: t("usage:recap.facts.tokens") },
      { value: formatNumber(review.activeDays), label: t("usage:recap.facts.activeDays") },
    ],
    streak: review.streak
      ? t("usage:recap.card.streak", { count: spanLength(review.streak) })
      : null,
    lines,
    source:
      coverage.counted < coverage.total
        ? t("usage:recap.card.partial", {
            read: formatNumber(coverage.counted),
            total: formatNumber(coverage.total),
          })
        : t("usage:recap.card.computers", { count: coverage.counted }),
  };
}

/** The same words as plain text: what "Copy text" copies, and the picture's description. */
export function cardText(words: CardWords): string {
  return [
    words.headline,
    ...words.figures.map((figure) =>
      i18n.t("usage:recap.card.row", { label: figure.label, value: figure.value }),
    ),
    ...(words.streak ? [words.streak] : []),
    ...words.lines.map((line) =>
      i18n.t("usage:recap.card.row", { label: line.label, value: line.value }),
    ),
    words.source,
  ].join("\n");
}

const CARD = { width: 1200, height: 1500, margin: 88 } as const;
/** The column of month names beside the ribbon. */
const MONTHS = 84;

type Palette = Record<"bg" | "fg" | "fg-2" | "fg-3" | "line-2" | "accent" | "accent-tx", string>;

/** The theme's colours as the browser resolves them, whatever they are written as. */
function readPalette(): Palette {
  const probe = document.createElement("span");
  document.body.append(probe);
  const read = (token: keyof Palette) => {
    probe.style.color = `var(--${token})`;
    return getComputedStyle(probe).color;
  };
  const palette: Palette = {
    bg: read("bg"),
    fg: read("fg"),
    "fg-2": read("fg-2"),
    "fg-3": read("fg-3"),
    "line-2": read("line-2"),
    accent: read("accent"),
    "accent-tx": read("accent-tx"),
  };
  probe.remove();
  return palette;
}

/** Writes one line at `size`, smaller when it would run past `room`. */
function writeLine(
  context: CanvasRenderingContext2D,
  text: string,
  x: number,
  y: number,
  style: { size: number; weight: number; color: string; font: string; room: number },
): void {
  const set = (size: number) => {
    context.font = `${style.weight} ${size}px ${style.font}`;
  };
  set(style.size);
  const width = context.measureText(text).width;
  let visible = text;
  if (width > style.room) {
    set(Math.max(24, Math.floor((style.size * style.room) / width)));
    // Keep long model aliases readable on the picture. The plain text
    // version still contains the entire name.
    if (context.measureText(text).width > style.room) {
      const chars = Array.from(text);
      let first = 0;
      let last = chars.length;
      while (first < last) {
        const count = Math.ceil((first + last) / 2);
        const candidate = `${chars.slice(0, count).join("")}…`;
        if (context.measureText(candidate).width <= style.room) first = count;
        else last = count - 1;
      }
      visible = `${chars.slice(0, first).join("")}…`;
    }
  }
  context.fillStyle = style.color;
  context.fillText(visible, x, y);
}

/** Draws the picture; null where there is no canvas to draw on. */
export async function drawCard(review: YearReview, words: CardWords): Promise<Blob | null> {
  const canvas = document.createElement("canvas");
  canvas.width = CARD.width;
  canvas.height = CARD.height;
  const context = canvas.getContext("2d");
  if (!context) return null;
  const font = getComputedStyle(document.body).fontFamily;
  // The face may not have been used at this weight yet; without it the
  // picture would be drawn in the system's font.
  await document.fonts?.load(`600 92px ${font}`, words.headline).catch(() => undefined);

  const palette = readPalette();
  const left = CARD.margin;
  const room = CARD.width - 2 * CARD.margin;
  const line = (
    text: string,
    x: number,
    y: number,
    size: number,
    color: keyof Palette,
    weight = 400,
    width = room,
  ) => writeLine(context, text, x, y, { size, weight, color: palette[color], font, room: width });

  context.fillStyle = palette.bg;
  context.fillRect(0, 0, CARD.width, CARD.height);
  line(words.headline, left, 178, 92, "fg", 600);

  // The year, as on screen: graphite, with the longest streak in blue.
  const scale = (room - MONTHS) / RIBBON.width;
  const top = 262;
  for (let month = 0; month < 12; month++) {
    const y = top + RIBBON.row * scale * (month + 0.5) + 8;
    line(monthName(review.year, month, "short"), left, y, 24, "fg-3", 400, MONTHS - 12);
  }
  context.save();
  context.translate(left + MONTHS, top);
  context.scale(scale, scale);
  if (review.lastDay < review.days.length - 1) {
    context.strokeStyle = palette["line-2"];
    context.lineWidth = 1;
    context.setLineDash([1, 5]);
    const rest = { from: review.lastDay + 1, to: review.days.length - 1 };
    context.stroke(new Path2D(centrePath(review, rest)));
  }
  context.fillStyle = palette["fg-2"];
  context.fill(new Path2D(ribbonPath(review, { from: 0, to: review.lastDay })));
  if (review.streak) {
    context.fillStyle = palette.accent;
    context.fill(new Path2D(ribbonPath(review, review.streak)));
  }
  context.restore();

  let y = top + RIBBON.height * scale + 58;
  if (words.streak) line(words.streak, left + MONTHS, y, 32, "accent-tx", 500, room - MONTHS);

  y += 142;
  const column = room / words.figures.length;
  words.figures.forEach((figure, index) => {
    const x = left + column * index;
    line(figure.value, x, y, 84, "fg", 600, column - 32);
    line(figure.label, x, y + 46, 30, "fg-2", 400, column - 32);
  });

  y += 142;
  for (const row of words.lines) {
    line(row.label, left, y, 30, "fg-2", 400, column - 32);
    line(row.value, left + column, y, 30, "fg", 500, column);
    y += 52;
  }

  const foot = CARD.height - CARD.margin;
  line(words.source, left, foot, 28, "fg-3", 400, room - 160);
  context.textAlign = "right";
  // i18n-ignore-next-line: the product's name
  line("rein", CARD.width - CARD.margin, foot, 36, "fg", 600, 140);

  return new Promise((resolve) => canvas.toBlob(resolve, "image/png"));
}

export function cardFileName(year: number): string {
  return `rein-${year}.png`;
}

/**
 * Saves the picture through a temporary anchor. Its URL lives on for a while:
 * WebKit can cancel a download whose blob URL is revoked in the same tick.
 */
export function saveCard(blob: Blob, year: number): void {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = cardFileName(year);
  anchor.rel = "noopener";
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

/** Whether this webview can put a picture on the clipboard. */
export function canCopyCard(): boolean {
  return typeof ClipboardItem !== "undefined" && typeof navigator.clipboard?.write === "function";
}

export async function copyCard(blob: Blob): Promise<void> {
  await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
}

function cardFile(blob: Blob, year: number): File {
  return new File([blob], cardFileName(year), { type: "image/png" });
}

/** Whether the system's share sheet takes the picture itself, not only text. */
export function canShareCard(blob: Blob, year: number): boolean {
  return navigator.canShare?.({ files: [cardFile(blob, year)] }) === true;
}

/** Opens the share sheet with the picture; closing it is not a failure. */
export async function shareCard(
  blob: Blob,
  year: number,
): Promise<"shared" | "cancelled" | "failed"> {
  try {
    await navigator.share({ files: [cardFile(blob, year)] });
    return "shared";
  } catch (error) {
    return error instanceof DOMException && error.name === "AbortError" ? "cancelled" : "failed";
  }
}
