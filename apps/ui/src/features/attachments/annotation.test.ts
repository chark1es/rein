import { describe, expect, it } from "vitest";

import {
  addMark,
  annotatedName,
  arrowHead,
  flattenSize,
  isMeaningful,
  MAX_CANVAS_AREA,
  MAX_CANVAS_SIDE,
  type Mark,
  type MarkCanvas,
  paintMarks,
  redoMarks,
  startHistory,
  undoMarks,
} from "./annotation";

const pen = (x: number): Mark => ({
  kind: "pen",
  color: "#e5484d",
  width: 3,
  points: [
    { x, y: 0 },
    { x: x + 10, y: 10 },
  ],
});

describe("undo and redo", () => {
  it("steps back and forward through whole edits and drops the redo branch on a new edit", () => {
    let history = startHistory();
    history = addMark(history, pen(1));
    history = addMark(history, pen(2));
    expect(history.present).toHaveLength(2);

    history = undoMarks(history);
    expect(history.present).toEqual([pen(1)]);
    history = undoMarks(history);
    expect(history.present).toEqual([]);
    // Nothing more to undo: the same history comes back.
    expect(undoMarks(history)).toBe(history);

    history = redoMarks(history);
    expect(history.present).toEqual([pen(1)]);
    history = addMark(history, pen(3));
    expect(history.present).toEqual([pen(1), pen(3)]);
    expect(history.future).toEqual([]);
    expect(redoMarks(history)).toBe(history);
  });

  it("reopens on the marks saved before, so Undo can take them off again", () => {
    let history = startHistory([pen(1)]);
    expect(history.present).toEqual([pen(1)]);
    expect(history.past).toEqual([]);
    history = addMark(history, pen(2));
    expect(undoMarks(history).present).toEqual([pen(1)]);
  });
});

describe("flatten size", () => {
  it("keeps the original pixels when a canvas can hold them", () => {
    expect(flattenSize(1920, 1080)).toEqual({ width: 1920, height: 1080, scale: 1 });
    expect(flattenSize(4000, 3000)).toEqual({ width: 4000, height: 3000, scale: 1 });
  });

  it("scales a huge image down to what every webview can draw, keeping its shape", () => {
    const wide = flattenSize(20_000, 1_000);
    expect(wide.width).toBeLessThanOrEqual(MAX_CANVAS_SIDE);
    expect(wide.width / wide.height).toBeCloseTo(20, 1);

    const big = flattenSize(6_000, 6_000);
    expect(big.width * big.height).toBeLessThanOrEqual(MAX_CANVAS_AREA);
    expect(big.width).toBe(big.height);
    expect(big.scale).toBeLessThan(1);
  });

  it("refuses an empty image", () => {
    expect(flattenSize(0, 10)).toEqual({ width: 0, height: 0, scale: 1 });
  });
});

describe("marks", () => {
  it("drops taps and zero-length drags", () => {
    expect(isMeaningful({ ...pen(0), points: [{ x: 0, y: 0 }] } as Mark)).toBe(false);
    expect(
      isMeaningful({
        kind: "arrow",
        color: "#fff",
        width: 3,
        from: { x: 0, y: 0 },
        to: { x: 2, y: 2 },
      }),
    ).toBe(false);
    expect(
      isMeaningful({ kind: "text", color: "#fff", size: 18, at: { x: 0, y: 0 }, text: "  " }),
    ).toBe(false);
    expect(isMeaningful(pen(0))).toBe(true);
  });

  it("gives an arrow a head that points at its end", () => {
    const head = arrowHead({ x: 0, y: 0 }, { x: 100, y: 0 }, 4);
    expect(head).not.toBeNull();
    const [left, right] = head ?? [];
    expect(left?.x).toBeLessThan(100);
    expect(right?.x).toBeLessThan(100);
    expect(left?.y).toBeCloseTo(-(right?.y ?? 0));
    expect(arrowHead({ x: 0, y: 0 }, { x: 1, y: 0 }, 4)).toBeNull();
  });

  it("names the flattened file as a PNG", () => {
    expect(annotatedName("screenshot.jpeg")).toBe("screenshot.png");
    expect(annotatedName("photo")).toBe("photo.png");
    expect(annotatedName(".hidden")).toBe(".hidden.png");
  });
});

describe("painting", () => {
  it("draws every mark at the flatten scale, in order", () => {
    const calls: string[] = [];
    const canvas: MarkCanvas = {
      strokeStyle: "",
      fillStyle: "",
      lineWidth: 0,
      lineCap: "butt",
      lineJoin: "miter",
      font: "",
      textBaseline: "alphabetic",
      save: () => calls.push("save"),
      restore: () => calls.push("restore"),
      scale: (x, y) => calls.push(`scale ${x} ${y}`),
      beginPath: () => calls.push("begin"),
      moveTo: (x, y) => calls.push(`move ${x} ${y}`),
      lineTo: (x, y) => calls.push(`line ${x} ${y}`),
      stroke: () => calls.push(`stroke ${canvas.strokeStyle} ${canvas.lineWidth}`),
      strokeRect: (x, y, w, h) => calls.push(`rect ${x} ${y} ${w} ${h}`),
      strokeText: (text) => calls.push(`outline ${text}`),
      fillText: (text) => calls.push(`fill ${text} ${canvas.fillStyle}`),
    } as MarkCanvas;

    paintMarks(
      canvas,
      [
        pen(0),
        { kind: "rect", color: "#30a46c", width: 2, from: { x: 50, y: 40 }, to: { x: 10, y: 20 } },
        { kind: "text", color: "#ffffff", size: 18, at: { x: 5, y: 5 }, text: "here" },
      ],
      0.5,
    );

    expect(calls).toEqual([
      "save",
      "scale 0.5 0.5",
      "begin",
      "move 0 0",
      "line 10 10",
      "stroke #e5484d 3",
      // A box dragged up and left is the same box.
      "rect 10 20 40 20",
      "outline here",
      "fill here #ffffff",
      "restore",
    ]);
  });
});
