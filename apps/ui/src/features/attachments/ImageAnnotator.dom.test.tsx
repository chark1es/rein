// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const mocks = vi.hoisted(() => ({
  flattened: null as File | null,
  replace: vi.fn(() => true),
}));

vi.mock("./annotation", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./annotation")>();
  return { ...actual, flattenImage: async () => mocks.flattened };
});

vi.mock("./use-attachments", () => ({ replaceAttachmentFile: mocks.replace }));

import { type Mark, penPath } from "./annotation";
import { MAX_ATTACHMENT_BYTES } from "./chunker";
import { ImageAnnotator } from "./ImageAnnotator";

await ensureNamespaces(["composer"]);

const mark: Mark = {
  kind: "arrow",
  color: "#e5484d",
  width: 3,
  from: { x: 0, y: 0 },
  to: { x: 40, y: 40 },
};

beforeAll(() => {
  URL.createObjectURL ??= () => "blob:preview";
  URL.revokeObjectURL ??= () => undefined;
});

afterEach(() => {
  cleanup();
  mocks.replace.mockClear();
  mocks.flattened = null;
});

describe("saving a drawing", () => {
  it("stays open with the marks when the flattened image is over the limit", async () => {
    const huge = new File([new Uint8Array([1])], "shot.png", { type: "image/png" });
    Object.defineProperty(huge, "size", { value: MAX_ATTACHMENT_BYTES + 1 });
    mocks.flattened = huge;
    const onClose = vi.fn();
    const original = new File([new Uint8Array([1, 2, 3])], "shot.jpg", { type: "image/jpeg" });
    render(
      <ImageAnnotator
        itemKey="att-1"
        original={original}
        initialMarks={[mark]}
        annotated
        onClose={onClose}
      />,
    );

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
    });

    expect(mocks.replace).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toMatch(/over the .* limit/);
    // Restore and the drawing are still there to use.
    expect(screen.getByRole("button", { name: /Restore/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Save" })).not.toHaveProperty("disabled", true);
  });

  it("swaps the chip and closes when the drawing fits", async () => {
    mocks.flattened = new File([new Uint8Array([9, 9])], "shot.png", { type: "image/png" });
    const onClose = vi.fn();
    const original = new File([new Uint8Array([1, 2, 3])], "shot.jpg", { type: "image/jpeg" });
    render(
      <ImageAnnotator
        itemKey="att-1"
        original={original}
        initialMarks={[mark]}
        annotated={false}
        onClose={onClose}
      />,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
    });
    expect(mocks.replace).toHaveBeenCalledWith("att-1", mocks.flattened, {
      original,
      marks: [mark],
    });
    expect(onClose).toHaveBeenCalled();
  });
});

describe("drawing a pen stroke", () => {
  const frames = new Map<number, FrameRequestCallback>();
  let asked = 0;
  const paint = () =>
    act(() => {
      const due = [...frames.values()];
      frames.clear();
      for (const frame of due) frame(0);
    });
  const surface = () => screen.getByRole("img", { name: /shot\.png/ });
  const strokes = () =>
    [...surface().querySelectorAll("path")].map((path) => path.getAttribute("d"));
  const at = (x: number, y: number) => ({
    pointerId: 1,
    pointerType: "pen",
    button: 0,
    clientX: x,
    clientY: y,
  });
  const points = (count: number) =>
    Array.from({ length: count }, (_, index) => ({ x: index, y: (index * 7) % 50 }));

  beforeEach(() => {
    Element.prototype.setPointerCapture ??= () => undefined;
    render(
      <ImageAnnotator
        itemKey="att-1"
        original={new File([new Uint8Array([1])], "shot.png", { type: "image/png" })}
        initialMarks={[]}
        annotated={false}
        onClose={vi.fn()}
      />,
    );
    const image = document.querySelector("img[draggable=false]") as HTMLImageElement;
    Object.defineProperty(image, "naturalWidth", { value: 4000 });
    Object.defineProperty(image, "naturalHeight", { value: 100 });
    fireEvent.load(image);
    // From here on: the dialog opened with the real ones.
    frames.clear();
    vi.stubGlobal("requestAnimationFrame", (frame: FrameRequestCallback) => {
      asked += 1;
      frames.set(asked, frame);
      return asked;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => frames.delete(id));
  });
  afterEach(() => vi.unstubAllGlobals());

  /** Draws through `path`, all of it between two frames. */
  function draw(path: { x: number; y: number }[]) {
    const [first, ...rest] = path;
    fireEvent.pointerDown(surface(), at(first?.x ?? 0, first?.y ?? 0));
    for (const { x, y } of rest) fireEvent.pointerMove(surface(), at(x, y));
  }

  it("is drawn once per frame, with every point, and saved as it was drawn", async () => {
    const path = points(500);
    draw(path);
    expect(frames.size).toBe(1);
    expect(strokes()).toEqual(["M 0 0"]);
    paint();
    expect(strokes()).toEqual([penPath(path)]);
    fireEvent.pointerUp(surface(), at(0, 0));
    expect(strokes()).toEqual([penPath(path)]);

    mocks.flattened = new File([new Uint8Array([9])], "shot.png", { type: "image/png" });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
    });
    const [, , saved] = mocks.replace.mock.calls[0] as unknown as [
      string,
      File,
      { marks: Extract<Mark, { kind: "pen" }>[] },
    ];
    expect(saved.marks.map((each) => each.points)).toEqual([path]);
  });

  it("is one step for Undo and Redo, also when it ends between two frames", () => {
    draw(points(20));
    fireEvent.pointerUp(surface(), at(0, 0));
    expect(strokes()).toEqual([penPath(points(20))]);
    fireEvent.click(screen.getByRole("button", { name: /^Undo/ }));
    expect(strokes()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: /^Redo/ }));
    expect(strokes()).toEqual([penPath(points(20))]);
  });

  it("leaves nothing behind when the pointer is taken away", () => {
    draw(points(20));
    fireEvent.pointerCancel(surface(), at(0, 0));
    paint();
    expect(strokes()).toEqual([]);
    expect(screen.getByRole("button", { name: /^Undo/ })).toHaveProperty("disabled", true);
  });
});

it("says so when the image itself does not open", () => {
  const original = new File(["<html>"], "shot.png", { type: "image/png" });
  render(
    <ImageAnnotator
      itemKey="att-1"
      original={original}
      initialMarks={[]}
      annotated={false}
      onClose={vi.fn()}
    />,
  );
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.error(document.querySelector("img[draggable=false]") as HTMLImageElement);
  expect(screen.getByRole("alert").textContent).toMatch(/can’t be opened here/);
});
