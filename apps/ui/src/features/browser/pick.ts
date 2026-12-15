/**
 * A picked element, as the page described it, and what goes into the draft
 * (ADR-148): a short block of text naming the page, the element's selector,
 * its text and its box, plus a crop of the tab's screenshot around it.
 */

import { i18n } from "@/lib/i18n";
import { type Forwarded, shownUrl } from "./address";

export type PickedRect = { x: number; y: number; width: number; height: number };

export type PickedElement = {
  selector: string;
  tag: string;
  role: string;
  name: string;
  text: string;
  rect: PickedRect;
  viewport: { width: number; height: number };
  url: string;
  title: string;
};

function isRect(value: unknown): value is PickedRect {
  if (!value || typeof value !== "object") return false;
  const rect = value as Record<string, unknown>;
  return ["x", "y", "width", "height"].every(
    (key) => typeof rect[key] === "number" && Number.isFinite(rect[key]),
  );
}

function text(value: unknown, max: number): string {
  return typeof value === "string" ? value.slice(0, max) : "";
}

/**
 * Reads the page's answer, keeping only the fields the draft uses at their
 * own size: the page wrote it, so it is checked, not trusted.
 */
export function readPicked(value: unknown): PickedElement | null {
  if (!value || typeof value !== "object") return null;
  const raw = value as Record<string, unknown>;
  const viewport = raw.viewport as Record<string, unknown> | undefined;
  if (!isRect(raw.rect) || !viewport) return null;
  const width = Number(viewport.width);
  const height = Number(viewport.height);
  if (!(width > 0) || !(height > 0)) return null;
  return {
    selector: text(raw.selector, 400),
    tag: text(raw.tag, 40),
    role: text(raw.role, 40),
    name: text(raw.name, 200),
    text: text(raw.text, 500),
    rect: raw.rect,
    viewport: { width, height },
    url: text(raw.url, 2000),
    title: text(raw.title, 200),
  };
}

/** Collapses whitespace and keeps a fenced block from ending early. */
function line(value: string): string {
  return value.replace(/\s+/g, " ").replace(/`/g, "'").trim();
}

/**
 * The text added to the draft for a picked element. A forwarded page reads
 * as its server's own `localhost:<port>` address.
 */
export function pickedText(element: PickedElement, forwarded: Forwarded | null): string {
  const t = i18n.getFixedT(null, "browser");
  const url = shownUrl(element.url, forwarded);
  const { x, y, width, height } = element.rect;
  const rows = [
    `${t("pick.draft.element")}: \`${line(element.selector) || element.tag}\``,
    element.name && element.name !== element.text
      ? `${t("pick.draft.name")}: ${line(element.name)}`
      : null,
    element.text ? `${t("pick.draft.text")}: ${line(element.text)}` : null,
    `${t("pick.draft.box")}: ${Math.round(width)} × ${Math.round(height)} @ ${Math.round(x)}, ${Math.round(y)} (${t("pick.draft.viewport")} ${element.viewport.width} × ${element.viewport.height})`,
  ].filter(Boolean);
  const heading = element.title
    ? t("pick.draft.headingTitled", { title: line(element.title), url })
    : t("pick.draft.heading", { url });
  return [heading, ...rows.map((row) => `- ${row}`)].join("\n");
}

/**
 * The part of a screenshot (`imageWidth` device pixels across a viewport of
 * `viewport.width` CSS pixels) to keep for an element: its box with a margin,
 * grown toward a square, inside the image.
 */
export function cropRect(
  element: Pick<PickedElement, "rect" | "viewport">,
  imageWidth: number,
  imageHeight: number,
  margin = 12,
): PickedRect | null {
  if (!(imageWidth > 0 && imageHeight > 0)) return null;
  const scale = imageWidth / element.viewport.width;
  const left = Math.max(0, Math.floor((element.rect.x - margin) * scale));
  const top = Math.max(0, Math.floor((element.rect.y - margin) * scale));
  const right = Math.min(
    imageWidth,
    Math.ceil((element.rect.x + element.rect.width + margin) * scale),
  );
  const bottom = Math.min(
    imageHeight,
    Math.ceil((element.rect.y + element.rect.height + margin) * scale),
  );
  if (right - left < 2 || bottom - top < 2) return null;
  // The draft's chip shows a square thumbnail that covers its box: a wide,
  // short crop would lose its ends there ("41,902" read as "902"). Grow the
  // shorter side toward a square around the element, within the image.
  const grow = (start: number, end: number, want: number, limit: number) => {
    const size = Math.min(limit, Math.max(end - start, want));
    const from = Math.round((start + end) / 2 - size / 2);
    const clamped = Math.max(0, Math.min(limit - size, from));
    return [clamped, clamped + size] as const;
  };
  const side = Math.max(right - left, bottom - top);
  const [x0, x1] = grow(left, right, side, imageWidth);
  const [y0, y1] = grow(top, bottom, side, imageHeight);
  return { x: x0, y: y0, width: x1 - x0, height: y1 - y0 };
}

/** Crops `image` (PNG bytes) to `rect` and returns a PNG file. */
export async function cropImage(image: Blob, rect: PickedRect, name: string): Promise<File> {
  const bitmap = await createImageBitmap(image);
  try {
    const canvas = document.createElement("canvas");
    canvas.width = rect.width;
    canvas.height = rect.height;
    const context = canvas.getContext("2d");
    // i18n-ignore-next-line: a developer-facing failure
    if (!context) throw new Error("no 2D canvas");
    context.drawImage(
      bitmap,
      rect.x,
      rect.y,
      rect.width,
      rect.height,
      0,
      0,
      rect.width,
      rect.height,
    );
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
    // i18n-ignore-next-line: a developer-facing failure
    if (!blob) throw new Error("the crop could not be encoded");
    return new File([blob], name, { type: "image/png" });
  } finally {
    bitmap.close();
  }
}

/** A file name for a capture of `url` at `when`. */
export function captureName(kind: "element" | "page", url: string, when = new Date()): string {
  let host = "page";
  try {
    host = new URL(url).host.replace(/[^a-zA-Z0-9.-]+/g, "-") || "page";
  } catch {
    // keep the default
  }
  const stamp = [when.getHours(), when.getMinutes(), when.getSeconds()]
    .map((part) => String(part).padStart(2, "0"))
    .join("");
  return `${kind}-${host}-${stamp}.png`;
}
