// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { FsSearchMatch } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { SearchPanel } from "./SearchPanel";
import type { SearchState } from "./useIdeSession";

await ensureNamespaces(["ide"]);
afterEach(cleanup);

const search: SearchState = {
  query: "word",
  regex: false,
  caseSensitive: false,
  glob: null,
  searchId: "s1",
  running: false,
  results: [],
  stale: false,
  truncated: false,
  error: null,
};

describe("the IDE's search panel", () => {
  it("draws its results once while the editor beside it is typed in", () => {
    let drawn = 0;
    const match = {
      path: "a.ts",
      line_number: 1,
      column: 1,
      get preview() {
        drawn += 1;
        return "a word";
      },
    } as unknown as FsSearchMatch;
    const onOpen = vi.fn();
    const results = [match];
    const panel = () => (
      <SearchPanel
        search={{ ...search, results }}
        onQuery={() => undefined}
        onOption={() => undefined}
        onRun={() => undefined}
        onOpen={onOpen}
      />
    );
    const { rerender } = render(panel());
    expect(drawn).toBe(1);
    rerender(panel());
    expect(drawn).toBe(1);
    fireEvent.click(screen.getByText("a word"));
    expect(onOpen).toHaveBeenCalledWith("a.ts", 1);
  });

  it("holds the last search's matches in place, out of reach, while another runs", () => {
    const results = [{ path: "a.ts", line_number: 1, column: 1, preview: "a word" }];
    const panel = (stale: boolean) => (
      <SearchPanel
        search={{ ...search, results, stale, running: stale }}
        onQuery={() => undefined}
        onOption={() => undefined}
        onRun={() => undefined}
        onOpen={() => undefined}
      />
    );
    const { rerender } = render(panel(true));
    expect(screen.getByText("a word").closest("[inert]")).not.toBeNull();
    rerender(panel(false));
    expect(screen.getByText("a word").closest("[inert]")).toBeNull();
  });

  it("leaves the focus ring on the file pattern field", () => {
    render(
      <SearchPanel
        search={search}
        onQuery={() => undefined}
        onOption={() => undefined}
        onRun={() => undefined}
        onOpen={() => undefined}
      />,
    );
    const field = screen.getByPlaceholderText<HTMLInputElement>("*.ts");
    expect(field.style.outline).toBe("");
    expect(field.style.outlineWidth).toBe("");
  });
});
