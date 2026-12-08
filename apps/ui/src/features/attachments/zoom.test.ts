import { describe, expect, it } from "vitest";
import {
  clampView,
  DOUBLE_TAP_SCALE,
  dismissOpacity,
  doubleTapView,
  dragAxis,
  fitSize,
  IDENTITY,
  isDoubleTap,
  MAX_SCALE,
  pinchView,
  resistPage,
  settleDismiss,
  settlePage,
  wheelView,
  zoomAt,
} from "./zoom";

const frame = { width: 390, height: 700 };

describe("fitting", () => {
  it("shrinks a large image into the frame and keeps its shape", () => {
    expect(fitSize({ width: 1170, height: 2532 }, frame)).toEqual({
      width: (1170 * 700) / 2532,
      height: 700,
    });
  });

  it("never enlarges a small image", () => {
    expect(fitSize({ width: 100, height: 50 }, frame)).toEqual({ width: 100, height: 50 });
  });

  it("treats an image with no size yet as empty", () => {
    expect(fitSize({ width: 0, height: 0 }, frame)).toEqual({ width: 0, height: 0 });
  });
});

describe("zooming", () => {
  const fitted = { width: 390, height: 260 };

  it("keeps the point under the fingers still", () => {
    const at = { x: 100, y: -40 };
    const view = zoomAt(IDENTITY, 2, at);
    // The image point under `at` is (at - offset) / scale, before and after.
    expect((at.x - view.x) / view.scale).toBeCloseTo(at.x);
    expect((at.y - view.y) / view.scale).toBeCloseTo(at.y);
    expect(view).toEqual({ scale: 2, x: -100, y: 40 });
  });

  it("follows two fingers spreading apart about where they landed", () => {
    const view = pinchView(
      IDENTITY,
      [
        { x: -50, y: 0 },
        { x: 50, y: 0 },
      ],
      [
        { x: -100, y: 0 },
        { x: 100, y: 0 },
      ],
    );
    expect(view).toEqual({ scale: 2, x: 0, y: 0 });
  });

  it("moves with the fingers' midpoint", () => {
    const view = pinchView(
      IDENTITY,
      [
        { x: -50, y: 0 },
        { x: 50, y: 0 },
      ],
      [
        { x: -30, y: 20 },
        { x: 70, y: 20 },
      ],
    );
    expect(view).toEqual({ scale: 1, x: 20, y: 20 });
  });

  it("lets a pinch overshoot while held, and settles inside the limits", () => {
    const tight = pinchView(
      IDENTITY,
      [
        { x: -100, y: 0 },
        { x: 100, y: 0 },
      ],
      [
        { x: -10, y: 0 },
        { x: 10, y: 0 },
      ],
    );
    expect(tight.scale).toBe(0.75);
    expect(clampView(tight, fitted, frame)).toEqual(IDENTITY);
    const wide = clampView({ scale: 9, x: 0, y: 0 }, fitted, frame);
    expect(wide.scale).toBe(MAX_SCALE);
  });

  it("keeps a zoomed image's edges on the frame's edges", () => {
    const view = clampView({ scale: 2, x: 5000, y: 5000 }, fitted, frame);
    // 780 wide in a 390 frame: 195 either way. 520 tall in 700: centred.
    expect(view).toEqual({ scale: 2, x: 195, y: 0 });
  });

  it("double tap zooms about the tapped point, and back out", () => {
    const zoomed = doubleTapView(IDENTITY, { x: 60, y: 0 }, fitted, frame);
    expect(zoomed.scale).toBe(DOUBLE_TAP_SCALE);
    expect(zoomed.x).toBeCloseTo(-90);
    expect(doubleTapView(zoomed, { x: 0, y: 0 }, fitted, frame)).toEqual(IDENTITY);
  });

  it("zooms in on a wheel or trackpad pinch and never below fit", () => {
    expect(wheelView(IDENTITY, -100, { x: 0, y: 0 }, fitted, frame).scale).toBeGreaterThan(1);
    expect(wheelView(IDENTITY, 400, { x: 0, y: 0 }, fitted, frame)).toEqual(IDENTITY);
  });
});

describe("swiping", () => {
  it("waits for a real movement before choosing an axis", () => {
    expect(dragAxis(3, 4)).toBeNull();
    expect(dragAxis(30, 4)).toBe("page");
    expect(dragAxis(4, -30)).toBe("dismiss");
  });

  it("turns a page after a quarter of the width or a flick", () => {
    expect(settlePage(-120, 0, 390, 0, 3)).toBe(1);
    expect(settlePage(-40, -0.8, 390, 0, 3)).toBe(1);
    expect(settlePage(40, 0.1, 390, 1, 3)).toBe(0);
    expect(settlePage(120, 0, 390, 1, 3)).toBe(-1);
  });

  it("has nothing before the first or after the last image", () => {
    expect(settlePage(200, 1, 390, 0, 3)).toBe(0);
    expect(settlePage(-200, -1, 390, 2, 3)).toBe(0);
    expect(resistPage(90, 0, 3)).toBe(30);
    expect(resistPage(90, 1, 3)).toBe(90);
  });

  it("closes on a long or fast vertical drag and fades the ground meanwhile", () => {
    expect(settleDismiss(150, 0, 700)).toBe(true);
    expect(settleDismiss(-40, -0.9, 700)).toBe(true);
    expect(settleDismiss(40, 0.1, 700)).toBe(false);
    expect(dismissOpacity(0, 700)).toBe(1);
    expect(dismissOpacity(210, 700)).toBeCloseTo(0.5);
    expect(dismissOpacity(5000, 700)).toBe(0.25);
  });

  it("knows a double tap from two separate taps", () => {
    const first = { at: 1000, point: { x: 10, y: 10 } };
    expect(isDoubleTap(first, 1200, { x: 14, y: 12 })).toBe(true);
    expect(isDoubleTap(first, 1400, { x: 14, y: 12 })).toBe(false);
    expect(isDoubleTap(first, 1200, { x: 90, y: 12 })).toBe(false);
    expect(isDoubleTap(null, 1200, { x: 10, y: 10 })).toBe(false);
  });
});
