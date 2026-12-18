// @vitest-environment jsdom

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { subagentStore } from "@/features/subagents/subagentStore";
import type { SubagentView, ToolCall } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { DelegatedItem } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

// Neither chunk arrives (offline, or renamed by a deploy).
vi.mock("@/features/subagents/SubagentHoverCard", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});
vi.mock("@/features/mcpApps/McpAppFrame", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});

const client = vi.hoisted(() => ({
  request: vi.fn(async () => ({ type: "subagents", subagents: [] })),
  onDevicesChanged: () => () => undefined,
}));
vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return { ...actual, getClient: () => client };
});

import { McpAppSlot } from "@/features/mcpApps/McpAppSlot";
import { DelegatedLine } from "./SubagentLine";

await ensureNamespaces(["thread", "common"]);

const initial = subagentStore.getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  subagentStore.setState(initial);
  vi.restoreAllMocks();
});

async function flush(): Promise<void> {
  for (let i = 0; i < 8; i += 1) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

const item: DelegatedItem = {
  kind: "delegated",
  itemId: "item_delegated_1",
  subagentId: "sa_1",
  threadId: "thr_child",
  task: "Port the parser",
  harness: "codex",
  host: "host_laptop",
  model: "gpt-test",
  state: "running",
  agentState: "thinking",
};

describe("thread parts whose code did not load", () => {
  it("keeps a subagent line's label when its hover card's chunk fails", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    subagentStore.setState({
      ...initial,
      byThread: {
        thr_parent: {
          views: {
            sa_1: {
              subagent_id: "sa_1",
              parent_thread_id: "thr_parent",
              child_thread_id: "thr_child",
              task: "Port the parser",
              harness: "codex",
              host: "host_laptop",
              model: "gpt-test",
              isolation: "shared",
              workspace_path: "/home/you/api",
              branch: null,
              depth: 1,
              state: "running",
              agent_state: "thinking",
              progress: {
                turns_started: 1,
                turns_completed: 0,
                tokens: 1_200,
                elapsed_ms: 95_000,
                current: "reading the grammar",
              },
              budget: { max_turns: null, max_wall_time_secs: null, max_tokens: null },
              context: { kind: "none" },
              credential: { label: "this computer's sign-in", shared_with_parent: true },
              created_at: new Date().toISOString(),
              started_at: new Date().toISOString(),
              finished_at: null,
              result: null,
              remote: null,
              nested: null,
            } as unknown as SubagentView,
          },
          loading: false,
          loaded: true,
          error: null,
        },
      },
    });
    render(<DelegatedLine item={item} threadId="thr_parent" />);
    await flush();
    const line = document.querySelector('[data-subagent-line="sa:sa_1"]');
    expect(line?.textContent).toContain("Port the parser");
    expect(screen.getByRole("button", { name: "Open" })).toBeTruthy();
  });

  it("shows Retry in an MCP App's place when its frame's chunk fails", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const toolCall = {
      tool_call_id: "tc_1",
      mcp_app: { resource_uri: "ui://demo/app" },
    } as unknown as ToolCall;
    render(<McpAppSlot threadId="thr_parent" toolCall={toolCall} />);
    await flush();
    expect(document.querySelector("[data-mcp-app-failed]")?.textContent).toContain(
      "This part didn’t load.",
    );
    expect(screen.getByRole("button", { name: /Retry/ })).toBeTruthy();
  });
});
