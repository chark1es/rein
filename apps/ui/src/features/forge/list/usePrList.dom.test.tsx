// @vitest-environment jsdom

import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import type { ForgePrSummary, ForgeRepoRef } from "@/gen";
import type { PrMemory } from "../pageMemory";
import type { PrRoute } from "../route/usePrRoute";
import type { ForgeApi } from "../store";
import { PR_LISTS } from "./listView";
import { usePrList } from "./usePrList";

afterEach(cleanup);

const repo: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

/** A computer whose list goes on for ever. */
function computer() {
  const listPrs = vi.fn(async (_repo: ForgeRepoRef, _filter: unknown, page: number) => ({
    prs: [{ repo, number: page } as ForgePrSummary],
    page,
    hasMore: true,
  }));
  return { listPrs, api: { listPrs } as unknown as ForgeApi };
}

it("reads a list again from one computer, whichever is in front by the next page", async () => {
  const first = computer();
  const other = computer();
  let front = first;
  first.listPrs.mockImplementation(async (_repo, _filter, page) => {
    // The page has not drawn the other computer yet.
    if (page === 1) front = other;
    return { prs: [{ repo, number: page } as ForgePrSummary], page, hasMore: true };
  });
  const source = { client: null, account: "a1", subject: "", era: 0 };
  const lists = {
    get: () => ({ prs: [], pages: 3, hasMore: true }),
  };
  const props = {
    memory: { lists, keepList: () => undefined } as unknown as PrMemory,
    route: {
      machine: null,
      away: false,
      access: { accounts: [], capabilities: [] },
      account: { status: "ready", id: "a1" },
      api: () => front.api,
    } as unknown as PrRoute,
    repo,
    list: PR_LISTS[0],
    branch: null,
    active: true,
    session: 1,
    round: 0,
    refusals: 0,
    source: () => source,
    onRefused: () => undefined,
    interrupted: () => false,
  };
  const { result } = renderHook(() => usePrList(props));
  await waitFor(() => expect(result.current.rows.map((pr) => pr.number)).toEqual([1, 2, 3]));
  expect(first.listPrs.mock.calls.map(([, , page]) => page)).toEqual([1, 2, 3]);
  expect(other.listPrs).not.toHaveBeenCalled();
});
