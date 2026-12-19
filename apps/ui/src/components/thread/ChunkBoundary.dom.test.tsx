// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { Suspense } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { BlockBoundary, ChunkBoundary } from "./ChunkBoundary";
import { lazyChunk } from "./lazyChunk";

beforeEach(() => {
  vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function Loaded({ word }: { word: string }) {
  return <p>loaded {word}</p>;
}

function Throws(): never {
  throw new Error("a real bug");
}

function Parsed({ text }: { text: string }) {
  if (text.includes("constructor")) throw new Error("parser edge case");
  return <p>parsed {text}</p>;
}

async function flush(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

describe("ChunkBoundary with lazyChunk", () => {
  it("shows the plain fallback when the code does not arrive, and Retry imports again", async () => {
    let fail = true;
    const load = vi.fn(async () => {
      if (fail) throw new TypeError("Failed to fetch dynamically imported module");
      return Loaded;
    });
    const chunk = lazyChunk(load);
    render(
      <ChunkBoundary
        reset={chunk.reset}
        fallback={(retry) => (
          <button type="button" onClick={retry}>
            plain form
          </button>
        )}
      >
        <Suspense fallback={<p>arriving</p>}>
          <chunk.Component word="fields" />
        </Suspense>
      </ChunkBoundary>,
    );
    await flush();
    expect(screen.getByText("plain form")).toBeTruthy();
    expect(load).toHaveBeenCalledTimes(1);

    fail = false;
    fireEvent.click(screen.getByText("plain form"));
    await flush();
    expect(screen.getByText("loaded fields")).toBeTruthy();
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("lets a later mount try again after a failure", async () => {
    let fail = true;
    const chunk = lazyChunk(async () => {
      if (fail) throw new Error("offline");
      return Loaded;
    });
    const tree = (word: string) => (
      <ChunkBoundary reset={chunk.reset} fallback={() => <p>source text</p>}>
        <Suspense fallback={null}>
          <chunk.Component word={word} />
        </Suspense>
      </ChunkBoundary>
    );
    const first = render(tree("one"));
    await flush();
    expect(screen.getByText("source text")).toBeTruthy();
    first.unmount();
    fail = false;
    render(tree("two"));
    await flush();
    expect(screen.getByText("loaded two")).toBeTruthy();
  });

  it("passes any other error on to the boundary above", async () => {
    const outer = vi.fn();
    render(
      <BlockBoundary text="outer source">
        <ChunkBoundary reset={() => outer()} fallback={() => <p>chunk fallback</p>}>
          <Throws />
        </ChunkBoundary>
      </BlockBoundary>,
    );
    expect(screen.queryByText("chunk fallback")).toBeNull();
    expect(screen.getByText("outer source")).toBeTruthy();
    expect(outer).not.toHaveBeenCalled();
  });
});

describe("BlockBoundary", () => {
  it("shows a block that fails to draw as its text, and tries again when the text changes", () => {
    const { rerender } = render(
      <>
        <BlockBoundary text="```constructor">
          <Parsed text="```constructor" />
        </BlockBoundary>
        <BlockBoundary text="fine">
          <Parsed text="fine" />
        </BlockBoundary>
      </>,
    );
    expect(document.querySelector("[data-block-fallback]")?.textContent).toBe("```constructor");
    expect(screen.getByText("parsed fine")).toBeTruthy();
    rerender(
      <>
        <BlockBoundary text="now fixed">
          <Parsed text="now fixed" />
        </BlockBoundary>
        <BlockBoundary text="fine">
          <Parsed text="fine" />
        </BlockBoundary>
      </>,
    );
    expect(screen.getByText("parsed now fixed")).toBeTruthy();
  });
});
