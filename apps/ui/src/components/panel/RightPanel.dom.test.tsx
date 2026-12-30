// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const near = vi.hoisted(() => [] as string[][]);
const showNear = vi.hoisted(() => (paths: string[]) => void near.push(paths));

// Only what the panel tells its changes is under test.
vi.mock("./usePanelChanges", () => ({
  usePanelChanges: () => ({ changes: null, showNear }),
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

afterEach(() => {
  cleanup();
  act(() => setIdeActivePath(null));
  near.length = 0;
});

it("counts a file as shown once the IDE has it on screen, not when it is chosen", () => {
  render(<RightPanel thread={thread} ide />);
  act(() => setIdeActivePath("a.ts"));
  expect(near).toEqual([]);
  act(() => setIdeActivePath("a.ts", "a.ts"));
  // A diff needs no tab of its own.
  act(() => setIdeActivePath("a.ts", "b.ts"));
  expect(near).toEqual([["a.ts"], ["b.ts"]]);
});
