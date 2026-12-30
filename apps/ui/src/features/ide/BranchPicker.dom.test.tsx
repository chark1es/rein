// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { FsBranchList } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

type Asked = {
  query: string;
  limit: number;
  cursor?: string;
  answer: (list: Partial<FsBranchList>) => Promise<void>;
  fail: (code: "conflict" | "internal") => Promise<void>;
};
const daemon = vi.hoisted(() => ({ asked: [] as unknown[] }));
const asked = daemon.asked as Asked[];

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({
    searchDetails: true,
    request: (body: { type: string; query: string; limit: number; cursor?: string }) =>
      new Promise((resolve, reject) => {
        daemon.asked.push({
          ...body,
          answer: (list: Partial<FsBranchList>) =>
            act(async () =>
              resolve({
                type: "fs_branches",
                branches: { branches: [], default_base: "main", current: "work", ...list },
              }),
            ),
          fail: (code: "conflict" | "internal") =>
            act(async () => reject(new ReinRequestError(protoError(code, "no")))),
        });
      }),
  }),
}));

import { BRANCH_PAGE, BRANCH_QUERY_MS, BranchPicker } from "./BranchPicker";

await ensureNamespaces(["ide", "common"]);
beforeAll(installPopupStubs);

const onChange = vi.fn();
beforeEach(() => {
  vi.useFakeTimers();
  asked.length = 0;
  onChange.mockClear();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const pass = (ms: number) => act(async () => vi.advanceTimersByTime(ms));
const picker = (base = "release") => (
  <BranchPicker host="h" workspace="/work" base={base} placeholder="Default" onChange={onChange} />
);
async function open(): Promise<void> {
  render(picker());
  fireEvent.click(screen.getByRole("button", { name: "Base branch: release" }));
  await pass(0);
}
const names = () => screen.queryAllByRole("option").map((row) => row.getAttribute("title"));
const field = () => screen.getByRole("combobox", { name: "Search branches" });
async function type(value: string): Promise<void> {
  await act(async () => {
    fireEvent.change(field(), { target: { value } });
  });
  await pass(BRANCH_QUERY_MS);
}
/** Walks the highlight to the last row. */
async function toLast(): Promise<void> {
  for (let step = names().length; step > 1; step -= 1) {
    fireEvent.keyDown(field(), { key: "ArrowDown" });
    await pass(0);
  }
}
const highlighted = () =>
  screen
    .queryAllByRole("option")
    .find((row) => row.hasAttribute("data-highlighted"))
    ?.getAttribute("title");

describe("the base branch picker of a daemon with pages (ADR-314)", () => {
  it("asks as it opens, and lists the current and the default branch once, at the top", async () => {
    render(picker());
    await pass(1_000);
    expect(asked).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Base branch: release" }));
    await pass(0);
    expect(asked[0]).toMatchObject({ query: "", limit: BRANCH_PAGE });
    expect(asked[0]).not.toHaveProperty("cursor");
    await asked[0]?.answer({ branches: ["fix/a", "main", "work"] });
    expect(names()).toEqual(["release", "main", "work", "fix/a"]);
    const inUse = screen.getByRole("group", { name: "In use" });
    expect(within(inUse).getAllByRole("option")).toHaveLength(3);
  });

  it("searches all branches, keeps those three in reach, and highlights the first match", async () => {
    await open();
    await asked[0]?.answer({ branches: ["old"] });
    await type("fix");
    expect(asked[1]).toMatchObject({ query: "fix" });
    // Enter chooses nothing while the branches are still those of the text before.
    fireEvent.keyDown(field(), { key: "Enter" });
    expect(onChange).not.toHaveBeenCalled();
    await asked[1]?.answer({ branches: ["fix/a", "fix/b"] });
    expect(names()).toEqual(["release", "main", "work", "fix/a", "fix/b"]);
    expect(highlighted()).toBe("fix/a");
    fireEvent.keyDown(field(), { key: "Enter" });
    expect(onChange).toHaveBeenCalledWith("fix/a");
  });

  it("drops an answer for a text typed over, also when that text is back", async () => {
    await open();
    await asked[0]?.answer({});
    await type("a");
    await type("ab");
    await type("a");
    expect(asked).toHaveLength(4);
    await asked[1]?.answer({ branches: ["stale"] });
    await asked[2]?.answer({ branches: ["stale-too"] });
    expect(names()).toEqual(["release", "main", "work"]);
    await asked[3]?.answer({ branches: ["a/1"] });
    expect(names()).toContain("a/1");
  });

  it("adds the next page to the end, once for each cursor", async () => {
    await open();
    await asked[0]?.answer({ branches: ["b1", "b2"], next_cursor: "c1" });
    await toLast();
    expect(asked).toHaveLength(2);
    expect(asked[1]).toMatchObject({ query: "", cursor: "c1" });
    await asked[1]?.answer({ branches: ["b3"] });
    expect(names()).toEqual(["release", "main", "work", "b1", "b2", "b3"]);
  });

  it("starts at the first page again when the branches changed", async () => {
    await open();
    await asked[0]?.answer({ branches: ["b1", "b2"], next_cursor: "c1" });
    await toLast();
    await asked[1]?.fail("conflict");
    expect(asked).toHaveLength(3);
    expect(asked[2]).toMatchObject({ query: "" });
    expect(asked[2]).not.toHaveProperty("cursor");
    await asked[2]?.answer({ branches: ["b2", "b9"] });
    expect(names()).toEqual(["release", "main", "work", "b2", "b9"]);
  });

  it("keeps the base in reach when the list fails, and asks again on Retry", async () => {
    await open();
    await asked[0]?.fail("internal");
    expect(screen.getByRole("alert").textContent).toBe("Couldn't load the branches.");
    expect(names()).toEqual(["release"]);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await asked[1]?.answer({ branches: ["b1"] });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(names()).toContain("b1");
  });

  it("closes on one Escape with text typed, and forgets it", async () => {
    await open();
    await asked[0]?.answer({});
    await type("fix");
    fireEvent.keyDown(field(), { key: "Escape" });
    await pass(1_000);
    await asked[1]?.answer({ branches: ["fix/a"] });
    expect(names()).not.toContain("fix/a");
    expect(onChange).not.toHaveBeenCalled();
  });
});
