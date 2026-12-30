/**
 * Drawing on an image attachment before it is sent (T3 Code's image
 * annotation, in rein's design language). Marks live in the image's own
 * pixel space, so they line up at any display size and flatten 1:1.
 */

export type Point = { x: number; y: number };

export type AnnotationTool = "pen" | "arrow" | "rect" | "text";

export type Mark =
  | { kind: "pen"; color: string; width: number; points: Point[] }
  | { kind: "arrow"; color: string; width: number; from: Point; to: Point }
  | { kind: "rect"; color: string; width: number; from: Point; to: Point }
  | { kind: "text"; color: string; size: number; at: Point; text: string };

/** Calm presets; red first, the usual colour for pointing at something. */
export const ANNOTATION_COLORS = [
  { id: "red", value: "#e5484d" },
  { id: "amber", value: "#f5a524" },
  { id: "green", value: "#30a46c" },
  { id: "blue", value: "#3e63dd" },
  { id: "white", value: "#ffffff" },
] as const;

export type AnnotationColorId = (typeof ANNOTATION_COLORS)[number]["id"];

/** Stroke width in screen pixels; the editor scales it into image pixels. */
export const STROKE_SCREEN_WIDTH = 3;
/** Label height in screen pixels. */
export const LABEL_SCREEN_SIZE = 18;
const LABEL_FONT = "600 {size}px system-ui, -apple-system, sans-serif";

/** Undo and redo over whole mark lists; every edit is one step. */
export type AnnotationHistory = {
  past: Mark[][];
  present: Mark[];
  future: Mark[][];
};

export function startHistory(marks: Mark[] = []): AnnotationHistory {
  return { past: [], present: marks, future: [] };
}

export function commitMarks(history: AnnotationHistory, next: Mark[]): AnnotationHistory {
  return { past: [...history.past, history.present], present: next, future: [] };
}

export function addMark(history: AnnotationHistory, mark: Mark): AnnotationHistory {
  return commitMarks(history, [...history.present, mark]);
}

export function undoMarks(history: AnnotationHistory): AnnotationHistory {
  const previous = history.past.at(-1);
  if (!previous) return history;
  return {
    past: history.past.slice(0, -1),
    present: previous,
    future: [history.present, ...history.future],
  };
}

export function redoMarks(history: AnnotationHistory): AnnotationHistory {
  const [next, ...rest] = history.future;
  if (!next) return history;
  return { past: [...history.past, history.present], present: next, future: rest };
}

/** A pen stroke shorter than this many points is a tap, not a mark. */
const MIN_PEN_POINTS = 2;

/** Whether a finished mark is worth keeping (a tap or a zero-length drag is not). */
export function isMeaningful(mark: Mark): boolean {
  switch (mark.kind) {
    case "pen":
      return mark.points.length >= MIN_PEN_POINTS;
    case "arrow":
    case "rect":
      return Math.hypot(mark.to.x - mark.from.x, mark.to.y - mark.from.y) >= mark.width * 2;
    case "text":
      return mark.text.trim().length > 0;
  }
}

/** A pen stroke's path data with one more point, so a stroke being drawn never starts over. */
export function growPenPath(path: string, point: Point): string {
  return path ? `${path} L ${point.x} ${point.y}` : `M ${point.x} ${point.y}`;
}

/** SVG path data for a pen stroke. */
export function penPath(points: readonly Point[]): string {
  return points.reduce(growPenPath, "");
}

/** The two ends of an arrow's head, or null for an arrow too short to have one. */
export function arrowHead(from: Point, to: Point, width: number): [Point, Point] | null {
  const length = Math.hypot(to.x - from.x, to.y - from.y);
  if (length < width) return null;
  const angle = Math.atan2(to.y - from.y, to.x - from.x);
  const head = Math.min(width * 4.5, length * 0.6);
  const side = (offset: number): Point => ({
    x: to.x - head * Math.cos(angle + offset),
    y: to.y - head * Math.sin(angle + offset),
  });
  return [side(-Math.PI / 7), side(Math.PI / 7)];
}

/** SVG path data for an arrow: the shaft, then the head. */
export function arrowPath(from: Point, to: Point, width: number): string {
  const head = arrowHead(from, to, width);
  const shaft = `M ${from.x} ${from.y} L ${to.x} ${to.y}`;
  if (!head) return shaft;
  const [left, right] = head;
  return `${shaft} M ${left.x} ${left.y} L ${to.x} ${to.y} L ${right.x} ${right.y}`;
}

/** The box a rectangle drag covers, whichever way it was dragged. */
export function rectBox(from: Point, to: Point) {
  return {
    x: Math.min(from.x, to.x),
    y: Math.min(from.y, to.y),
    width: Math.abs(to.x - from.x),
    height: Math.abs(to.y - from.y),
  };
}

export function labelFont(size: number): string {
  return LABEL_FONT.replace("{size}", String(size));
}

/** A dark or light halo, whichever stands out from the label's colour. */
export function labelOutline(color: string): string {
  return color.toLowerCase() === "#ffffff" ? "rgba(0,0,0,0.65)" : "rgba(255,255,255,0.9)";
}

/** Largest canvas side and area every supported webview can draw (iOS caps the area). */
export const MAX_CANVAS_SIDE = 8192;
export const MAX_CANVAS_AREA = 16_777_216;

/**
 * The flattened image's size: the original's own pixels, unless a webview
 * could not hold a canvas that large; then the largest size that fits, with
 * the same aspect ratio.
 */
export function flattenSize(
  width: number,
  height: number,
): { width: number; height: number; scale: number } {
  if (width <= 0 || height <= 0) return { width: 0, height: 0, scale: 1 };
  const scale = Math.min(
    1,
    MAX_CANVAS_SIDE / width,
    MAX_CANVAS_SIDE / height,
    Math.sqrt(MAX_CANVAS_AREA / (width * height)),
  );
  return {
    width: Math.max(1, Math.floor(width * scale)),
    height: Math.max(1, Math.floor(height * scale)),
    scale,
  };
}

/** The 2D canvas calls flattening makes; a fake in tests records them. */
export type MarkCanvas = Pick<
  CanvasRenderingContext2D,
  | "beginPath"
  | "moveTo"
  | "lineTo"
  | "stroke"
  | "strokeRect"
  | "fillText"
  | "strokeText"
  | "save"
  | "restore"
  | "scale"
> & {
  strokeStyle: CanvasRenderingContext2D["strokeStyle"];
  fillStyle: CanvasRenderingContext2D["fillStyle"];
  lineWidth: number;
  lineCap: CanvasLineCap;
  lineJoin: CanvasLineJoin;
  font: string;
  textBaseline: CanvasTextBaseline;
};

/** Paints marks (image pixels) onto a canvas `scale` times the image's size. */
export function paintMarks(context: MarkCanvas, marks: readonly Mark[], scale: number): void {
  context.save();
  context.scale(scale, scale);
  context.lineCap = "round";
  context.lineJoin = "round";
  for (const mark of marks) {
    if (mark.kind === "text") {
      context.font = labelFont(mark.size);
      context.textBaseline = "top";
      context.lineWidth = mark.size / 6;
      context.strokeStyle = labelOutline(mark.color);
      context.fillStyle = mark.color;
      context.strokeText(mark.text, mark.at.x, mark.at.y);
      context.fillText(mark.text, mark.at.x, mark.at.y);
      continue;
    }
    context.strokeStyle = mark.color;
    context.lineWidth = mark.width;
    if (mark.kind === "rect") {
      const box = rectBox(mark.from, mark.to);
      context.strokeRect(box.x, box.y, box.width, box.height);
      continue;
    }
    const lines: Point[][] =
      mark.kind === "pen"
        ? [mark.points]
        : (() => {
            const head = arrowHead(mark.from, mark.to, mark.width);
            return head
              ? [
                  [mark.from, mark.to],
                  [head[0], mark.to, head[1]],
                ]
              : [[mark.from, mark.to]];
          })();
    for (const line of lines) {
      const [first, ...rest] = line;
      if (!first) continue;
      context.beginPath();
      context.moveTo(first.x, first.y);
      for (const point of rest) context.lineTo(point.x, point.y);
      context.stroke();
    }
  }
  context.restore();
}

/** `photo.jpg` → `photo.png`: the flattened file is always a PNG. */
export function annotatedName(name: string): string {
  const dot = name.lastIndexOf(".");
  return `${dot > 0 ? name.slice(0, dot) : name}.png`;
}

/**
 * Paints the marks over the original pixels and encodes a PNG. Null when this
 * webview cannot decode the image or encode the canvas.
 */
export async function flattenImage(original: File, marks: readonly Mark[]): Promise<File | null> {
  const bitmap = await createImageBitmap(original, { imageOrientation: "from-image" }).catch(
    () => null,
  );
  if (!bitmap) return null;
  try {
    const size = flattenSize(bitmap.width, bitmap.height);
    const canvas = document.createElement("canvas");
    canvas.width = size.width;
    canvas.height = size.height;
    const context = canvas.getContext("2d");
    if (!context) return null;
    context.drawImage(bitmap, 0, 0, size.width, size.height);
    paintMarks(context, marks, size.scale);
    const blob = await new Promise<Blob | null>((resolve) =>
      canvas.toBlob((value) => resolve(value), "image/png"),
    );
    if (!blob) return null;
    return new File([blob], annotatedName(original.name), {
      type: "image/png",
      lastModified: Date.now(),
    });
  } finally {
    bitmap.close();
  }
}
