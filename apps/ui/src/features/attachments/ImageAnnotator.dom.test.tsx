// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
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

import type { Mark } from "./annotation";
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
