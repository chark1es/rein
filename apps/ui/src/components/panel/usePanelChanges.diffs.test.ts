// @vitest-environment jsdom

import { renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, ThreadSummary } from "@/gen";
import { type DiffsWanted, usePanelChanges } from "./usePanelChanges";

const mock = vi.hoisted(() => ({
  seen: [] as Array<{ type: string; path?: string }>,
  state: {
    logs: {
      th_1: { turns: [{ id: "turn_a", divider: false, items: [], status: "completed" }] },
    },
  },
}));

const files = ["a.ts", "b.ts", "c.ts"].map((path) => ({
  path,
  added: 1,
  removed: 0,
  before_etag: "x",
  after_etag: "y",
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  frontMachine: () => "A",
  machineRef: () => ({
    machine: "A",
    client: {
      request: async (request: ClientRequest) => {
        mock.seen.push({
          type: request.type,
          ...("path" in request ? { path: request.path as string } : {}),
        });
        if (request.type === "fs_turn_changes") {
          return {
            type: "fs_turn_changes",
            changes: { thread_id: "th_1", turn_id: "turn_a", files, complete: true, note: null },
          };
        }
        const path = (request as { path: string }).path;
        return {
          type: "fs_diff",
          diff: {
            path,
            against: { kind: "head" },
            label: "HEAD",
            before: "",
            after: "x\n",
            binary: false,
            too_large: false,
            note: null,
          },
        };
      },
    },
  }),
  pushToast: vi.fn(),
}));

const thread = { thread_id: "th_1", host: "h", workspace_path: "/w" } as ThreadSummary;

afterEach(() => {
  mock.seen = [];
});

function diffRequests(): string[] {
  return mock.seen.filter((request) => request.type === "fs_diff").map((r) => r.path ?? "");
}

describe("usePanelChanges diff loading", () => {
  it("asks for no diff while nothing draws one", async () => {
    const { result } = renderHook(() => usePanelChanges(thread, "none"));
    await waitFor(() => expect(result.current.changes?.files).toHaveLength(3));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(diffRequests()).toEqual([]);
  });

  it("asks only for the file the phone sheet shows", async () => {
    const { result, rerender } = renderHook(
      ({ wanted }: { wanted: DiffsWanted }) => usePanelChanges(thread, wanted),
      { initialProps: { wanted: { path: null } as DiffsWanted } },
    );
    await waitFor(() => expect(result.current.diffs["a.ts"]).toBeTruthy());
    expect(diffRequests()).toEqual(["a.ts"]);
    rerender({ wanted: { path: "c.ts" } });
    await waitFor(() => expect(result.current.diffs["c.ts"]).toBeTruthy());
    expect(diffRequests()).toEqual(["a.ts", "c.ts"]);
  });

  it("loads every file's diff for the desktop stream", async () => {
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(result.current.diffsLoading).toBe(false));
    await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(3));
    expect(diffRequests().sort()).toEqual(["a.ts", "b.ts", "c.ts"]);
  });
});
