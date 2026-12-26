import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { DRAW_TIMEOUT_MS, type DrawAnswer, drawDiagram, IDLE_MS, LOAD_TIMEOUT_MS } from "./draw";
import { cachedDrawing, canDraw, clearDrawings, DIAGRAM_MAX_CHARS } from "./drawings";

class FakeWorker {
  static all: FakeWorker[] = [];
  onmessage: ((event: { data: DrawAnswer }) => void) | null = null;
  onerror: (() => void) | null = null;
  asked: string[] = [];
  terminated = false;
  constructor() {
    FakeWorker.all.push(this);
  }
  postMessage({ source }: { source: string }) {
    this.asked.push(source);
  }
  terminate() {
    this.terminated = true;
  }
  say(data: DrawAnswer) {
    this.onmessage?.({ data });
  }
}

class RefusedWorker {
  constructor() {
    throw new Error("SecurityError");
  }
}

const drawing = { svg: "<svg/>", width: 10, height: 10 };
const never = () => false;
const settle = () => vi.advanceTimersByTimeAsync(0);
const workerAt = (index: number) => FakeWorker.all[index] as FakeWorker;

beforeEach(() => {
  vi.useFakeTimers();
  FakeWorker.all = [];
  clearDrawings();
  vi.stubGlobal("Worker", FakeWorker);
});

afterEach(async () => {
  // Lets the worker this test left go, so the next one starts its own.
  await vi.advanceTimersByTimeAsync(IDLE_MS + LOAD_TIMEOUT_MS);
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("drawDiagram", () => {
  it("draws one after another in one worker, keeps the results, and lets an idle worker go", async () => {
    const first = drawDiagram("a", "light", never);
    const second = drawDiagram("b", "light", never);
    await settle();
    expect(workerAt(0).asked).toEqual(["a"]);
    workerAt(0).say({ kind: "loaded" });
    workerAt(0).say({ kind: "done", drawing });
    expect(await first).toEqual(drawing);
    await settle();
    expect(workerAt(0).asked).toEqual(["a", "b"]);
    workerAt(0).say({ kind: "done", drawing: null });
    expect(await second).toBeNull();
    // Kept: neither asks again, the refused one included.
    expect(await drawDiagram("a", "light", never)).toEqual(drawing);
    expect(await drawDiagram("b", "light", never)).toBeNull();
    expect(workerAt(0).asked).toEqual(["a", "b"]);
    await vi.advanceTimersByTimeAsync(IDLE_MS);
    expect(workerAt(0).terminated).toBe(true);
    expect(FakeWorker.all).toHaveLength(1);
  });

  it("stops a drawing that takes too long, does not retry it, and goes on with the next", async () => {
    const slow = drawDiagram("slow", "light", never);
    const next = drawDiagram("next", "light", never);
    await settle();
    workerAt(0).say({ kind: "loaded" });
    await vi.advanceTimersByTimeAsync(DRAW_TIMEOUT_MS);
    expect(await slow).toBeNull();
    expect(workerAt(0).terminated).toBe(true);
    expect(cachedDrawing("slow", "light")).toBeNull();
    await settle();
    workerAt(1).say({ kind: "done", drawing });
    expect(await next).toEqual(drawing);
  });

  it("asks again after code that did not load", async () => {
    const stalled = drawDiagram("a", "light", never);
    await vi.advanceTimersByTimeAsync(LOAD_TIMEOUT_MS);
    expect(await stalled).toBeNull();
    const broken = drawDiagram("a", "light", never);
    await settle();
    workerAt(1).onerror?.();
    expect(await broken).toBeNull();
    const failed = drawDiagram("a", "light", never);
    await settle();
    workerAt(2).say({ kind: "failed" });
    expect(await failed).toBeNull();
    expect(cachedDrawing("a", "light")).toBeUndefined();
    const works = drawDiagram("a", "light", never);
    await settle();
    workerAt(3).say({ kind: "done", drawing });
    expect(await works).toEqual(drawing);
  });

  it("skips a block that went away before its turn", async () => {
    expect(await drawDiagram("gone", "light", () => true)).toBeNull();
    expect(FakeWorker.all).toHaveLength(0);
    expect(cachedDrawing("gone", "light")).toBeUndefined();
  });

  it("answers null where workers may not start", async () => {
    vi.stubGlobal("Worker", RefusedWorker);
    expect(await drawDiagram("a", "light", never)).toBeNull();
  });
});

it("draws only sources with something in them, up to the limit", () => {
  expect(canDraw("  \n")).toBe(false);
  expect(canDraw("x".repeat(DIAGRAM_MAX_CHARS))).toBe(true);
  expect(canDraw("x".repeat(DIAGRAM_MAX_CHARS + 1))).toBe(false);
});
