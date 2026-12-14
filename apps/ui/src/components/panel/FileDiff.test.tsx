// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { FsDiff } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

import { FileDiff } from "./FileDiff";

await ensureNamespaces(["ide"]);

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

afterEach(cleanup);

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
