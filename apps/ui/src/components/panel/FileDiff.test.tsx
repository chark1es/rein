// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LINE_PAGE } from "@/features/ide/diffPages";
import type { FsDiff } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const drawn = vi.hoisted(() => ({ lines: 0 }));
vi.mock("@/features/ide/highlight", async (original) => {
  const actual = await original<typeof import("@/features/ide/highlight")>();
  return {
    ...actual,
    renderTokens: (...args: Parameters<typeof actual.renderTokens>) => {
      drawn.lines += 1;
      return actual.renderTokens(...args);
    },
  };
});

import { ownedKey, pageOwner } from "@/lib/store/pageOwner";
import { FileDiff, forgetOpenedDiffs } from "./FileDiff";

await ensureNamespaces(["ide", "thread"]);

function diff(before: string | null, after: string | null): FsDiff {
  return {
    path: "a.txt",
    against: { kind: "head" },
    label: "HEAD",
    before,
    after,
    binary: false,
    too_large: false,
    note: null,
  };
}

function show(value: FsDiff) {
  render(
    <FileDiff
      path="a.txt"
      diff={value}
      added={0}
      removed={0}
      loading={false}
      onOpen={() => undefined}
    />,
  );
}

afterEach(() => {
  cleanup();
  forgetOpenedDiffs();
});

describe("the Changes panel's file diff", () => {
  it("names a line-ending change instead of an empty collapsed hunk", () => {
    show(diff("a\n", "a\r\n"));
    expect(
      screen.getByText("Line endings changed from LF to CRLF. Lines are compared without them."),
    ).toBeTruthy();
    expect(screen.queryByText(/Collapsed/)).toBeNull();
  });

  it("says an unchanged file has no changes", () => {
    show(diff("same\n", "same\n"));
    expect(screen.getByText("No changes: both sides read the same.")).toBeTruthy();
  });

  it("shows both line numbers for a change", () => {
    const { container } = render(
      <FileDiff
        path="a.txt"
        diff={diff("a\nb\n", "a\nB\n")}
        added={1}
        removed={1}
        loading={false}
        onOpen={() => undefined}
      />,
    );
    const removed = container.querySelector(".q-ln.d");
    expect(Array.from(removed?.querySelectorAll(".n") ?? []).map((n) => n.textContent)).toEqual([
      "2",
      "",
    ]);
  });

  it("keeps the line-ending notice beside a text edit", () => {
    show(diff("a\nb\n", "a\r\nB\r\n"));
    expect(
      screen.getByText("Line endings changed from LF to CRLF. Lines are compared without them."),
    ).toBeTruthy();
    expect(screen.getByText("B")).toBeTruthy();
  });

  it("shows no rows and no counts for a file with no earlier version", () => {
    const { container } = render(
      <FileDiff
        path="a.txt"
        diff={{
          ...diff(null, "line\n"),
          baseline: "unavailable",
          note: "No pre-turn snapshot for this file.",
        }}
        added={1}
        removed={0}
        loading={false}
        onOpen={() => undefined}
      />,
    );
    expect(
      screen.getByText("There is no earlier version of this file to compare with."),
    ).toBeTruthy();
    expect(container.querySelector(".q-ln")).toBeNull();
    expect(screen.queryByText("+1")).toBeNull();
  });

  it("draws no line of a file that grew too large, whose earlier text is there", () => {
    const { container } = render(
      <FileDiff
        path="a.txt"
        diff={{ ...diff("one\ntwo\n", null), too_large: true, note: "Too large." }}
        added={9}
        removed={0}
        loading={false}
        onOpen={() => undefined}
      />,
    );
    expect(container.querySelector(".q-ln")).toBeNull();
    expect(screen.getByText(/This file is too large to diff/)).toBeTruthy();
  });

  it("says there is no earlier version for an oversized file too", () => {
    render(
      <FileDiff
        path="a.txt"
        diff={{
          ...diff(null, null),
          too_large: true,
          baseline: "unavailable",
          note: "No pre-turn snapshot for this file.",
        }}
        added={0}
        removed={0}
        loading={false}
        onOpen={() => undefined}
      />,
    );
    expect(
      screen.getByText("There is no earlier version of this file to compare with."),
    ).toBeTruthy();
  });
});

describe("a long list of files in the Changes tab", () => {
  const open = () => undefined;
  const value = diff("a\nb\n", "a\nB\n");

  it("does not draw a file again when nothing about it changed", () => {
    const file = () => (
      <FileDiff path="a.txt" diff={value} added={1} removed={1} loading={false} onOpen={open} />
    );
    const { rerender } = render(<div>{file()}</div>);
    const before = drawn.lines;
    expect(before).toBeGreaterThan(0);
    rerender(<div data-changed>{file()}</div>);
    expect(drawn.lines).toBe(before);
  });

  it("mounts one page of a huge file, and the rest on request", () => {
    const after = `${Array.from({ length: LINE_PAGE + 500 }, (_, at) => `row ${at}`).join("\n")}\n`;
    const { container } = render(
      <FileDiff
        path="a.txt"
        diff={diff(null, after)}
        added={LINE_PAGE + 500}
        removed={0}
        loading={false}
        onOpen={open}
      />,
    );
    const rows = () => container.querySelectorAll(".q-ln").length;
    expect(rows()).toBe(LINE_PAGE);
    fireEvent.click(screen.getByRole("button", { name: "Show more · 500 lines not shown" }));
    expect(rows()).toBe(LINE_PAGE + 500);
    expect(screen.queryByRole("button", { name: /Show more/ })).toBeNull();
  });

  it("opens a long diff as far as it was, for the same comparison only", () => {
    const total = LINE_PAGE + 500;
    const after = `${Array.from({ length: total }, (_, at) => `row ${at}`).join("\n")}\n`;
    const of = (mode: string) => ownedKey(pageOwner("local"), "th_1", "turn_1", mode);
    const file = (comparison: string, value: FsDiff | null = diff(null, after)) => (
      <FileDiff
        path="a.txt"
        diff={value}
        added={total}
        removed={0}
        created
        loading={value === null ? "later" : false}
        onOpen={open}
        comparison={comparison}
      />
    );
    const first = render(file(of("agent")));
    const rows = () => first.container.ownerDocument.querySelectorAll(".q-ln").length;
    fireEvent.click(screen.getByRole("button", { name: /Show more/ }));
    expect(rows()).toBe(total);
    // The panel closed and opened: the room is there before the diff is.
    first.unmount();
    const again = render(file(of("agent"), null));
    const room = again.container.querySelector<HTMLElement>(".q-hunk-skel");
    expect(Number.parseInt(room?.style.height ?? "", 10)).toBeGreaterThan(total * 18);
    again.rerender(file(of("agent")));
    expect(rows()).toBe(total);
    again.rerender(file(of("head")));
    expect(rows()).toBe(LINE_PAGE);
  });

  it("keeps a placeholder's room from the counts, without bars until it is read", () => {
    const room = (added: number, loading: boolean | "later") => {
      const { container, unmount } = render(
        <FileDiff
          path="a.txt"
          diff={null}
          added={added}
          removed={0}
          created
          loading={loading}
          onOpen={open}
        />,
      );
      const box = container.querySelector<HTMLElement>(".q-hunk-skel");
      const found = {
        bars: container.querySelectorAll(".q-hunk-skel-line").length,
        height: box?.style.height ?? "",
      };
      unmount();
      return found;
    };
    // A hunk header, the lines, and the box's own 12 px.
    expect(room(3, "later")).toEqual({ bars: 0, height: `${4 * 18 + 12}px` });
    expect(room(100, "later").height).toBe(`${101 * 18 + 12}px`);
    expect(room(3, true).bars).toBe(4);
    expect(room(100, true).bars).toBeLessThan(100);
  });
});
