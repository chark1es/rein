// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

/** What each thread's changes were told, by one function for each as the real ones. */
const near = vi.hoisted(() => [] as [string, string[]][]);
const tellers = vi.hoisted(() => new Map<string, (paths: string[]) => void>());

// Only what the panel tells its changes is under test.
vi.mock("./usePanelChanges", () => ({
  usePanelChanges: ({ thread_id: id }: { thread_id: string }) => {
    const showNear = tellers.get(id) ?? ((paths: string[]) => void near.push([id, paths]));
    tellers.set(id, showNear);
    return { changes: null, showNear };
  },
}));
vi.mock("./ChangesSection", () => ({ ChangesSection: () => null }));
vi.mock("./WorkspaceFiles", () => ({ WorkspaceFiles: () => null }));
vi.mock("@/components/shell/lazyPanes", () => ({
  BrowserPane: () => null,
  DevicePanel: () => null,
}));
vi.mock("@/features/preview/PreviewPanel", () => ({ PreviewPanel: () => null }));
vi.mock("@/features/sideChats/SideChatPanel", () => ({ SideChatPanel: () => null }));
vi.mock("@/features/devices/devicesStore", () => ({
  useDevicesEnabled: () => false,
  useFrontClient: () => null,
}));
vi.mock("@/features/subagents/subagentStore", () => ({
  useSubagentCount: () => ({ total: 0, waiting: 0, running: 0 }),
}));

import { setIdeActivePath } from "@/lib/store/appStore";
import { RightPanel } from "./RightPanel";

await ensureNamespaces(["thread"]);

const thread = {
  thread_id: "th_1",
  host: "h",
  workspace_path: "/w",
  title: "Fix it",
  harness: "codex",
} as ThreadSummary;

const shown = (path: string, of = thread) => ({
  path,
  threadId: of.thread_id,
  workspace: of.workspace_path,
});

afterEach(() => {
  cleanup();
  act(() => setIdeActivePath(null));
  near.length = 0;
});

it("counts a file as shown once the IDE has it on screen, not when it is chosen", () => {
  render(<RightPanel thread={thread} ide />);
  act(() => setIdeActivePath("a.ts"));
  expect(near).toEqual([]);
  act(() => setIdeActivePath("a.ts", shown("a.ts")));
  // A diff needs no tab of its own.
  act(() => setIdeActivePath("a.ts", shown("b.ts")));
  expect(near).toEqual([
    ["th_1", ["a.ts"]],
    ["th_1", ["b.ts"]],
  ]);
});

it("takes no file of the last thread for another one, though both have that path", () => {
  const { rerender } = render(<RightPanel thread={thread} ide />);
  act(() => setIdeActivePath("README.md", shown("README.md")));
  near.length = 0;
  const other = { ...thread, thread_id: "th_2", workspace_path: "/other" };
  rerender(<RightPanel thread={other} ide />);
  expect(near).toEqual([]);
  act(() => setIdeActivePath("README.md", shown("README.md", other)));
  expect(near).toEqual([["th_2", ["README.md"]]]);
});
