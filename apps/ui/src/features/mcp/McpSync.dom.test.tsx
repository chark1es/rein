// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { McpRequest, McpServerView, ResponseBody } from "@/gen";

const mock = vi.hoisted(() => ({
  app: {
    connection: { status: "online" },
    localHostId: "atlas" as string | null,
    hosts: { atlas: { name: "atlas", online: true } } as Record<string, unknown>,
    ui: { layout: { librarySelected: "linear" } },
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.app),
  getState: () => mock.app,
  getClient: () => ({ onEvent: () => () => undefined, onReady: () => () => undefined }),
  onClientChange: () => () => undefined,
  navigate: vi.fn(),
  pushToast: vi.fn(),
  setLibrarySelected: vi.fn(),
}));

import { setLocalePreference } from "@/lib/i18n";
import { McpPage } from "./McpPage";
import { applyMcpEvent, loadMcpServers, resetMcpStore, setMcpRequesterForTests } from "./store";

const waiting: McpServerView = {
  id: "srv_9",
  name: "linear",
  transport: { type: "http", url: "https://mcp.linear.test/sse", header_keys: ["Authorization"] },
  tags: [],
  enabled: { by_harness: [], by_machine: [] },
  status: "waiting",
  tool_count: 0,
  last_error: null,
  runs_on: null,
  shared_to: [],
  imported_from: null,
  updated_at: "2026-12-11T10:00:00.000Z",
  sync: { from_machine: "desk", waiting: true },
};

beforeAll(async () => {
  await setLocalePreference("en");
});

beforeEach(() => {
  resetMcpStore();
});

afterEach(() => {
  cleanup();
  setMcpRequesterForTests(null);
});

describe("MCP sync on the MCP page (ADR-136)", () => {
  it("shows a synced server waiting for its secrets, and a conflict to settle", async () => {
    const sent: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      sent.push(request);
      return Promise.resolve({ type: "mcp_servers", servers: [waiting] } as ResponseBody);
    });
    await loadMcpServers();
    render(<McpPage />);
    act(() =>
      applyMcpEvent({
        type: "mcp_sync_changed",
        status: {
          state: "synced",
          last_sync: new Date().toISOString(),
          message: null,
          waiting: 1,
          conflicts: [
            {
              id: "name_srv_2",
              server: "github",
              kind: "same_name",
              mine: { type: "stdio", command: "uvx", args: [], cwd: null, env_keys: [] },
              theirs: { type: "stdio", command: "npx", args: [], cwd: null, env_keys: [] },
              at: "2026-12-11T10:00:00.000Z",
            },
          ],
        },
      }),
    );
    const main = screen.getByRole("main");
    const text = main.textContent ?? "";
    expect(text).toContain("Waiting for secrets from another machine");
    expect(text).toContain("From desk");
    expect(text).toContain("Two servers are called github");
    // A server that does not run here cannot be edited or tested yet.
    expect(screen.queryByRole("button", { name: /Edit/ })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Use the synced one" }));
    await act(async () => undefined);
    expect(sent).toContainEqual({
      type: "resolve_sync",
      conflict_id: "name_srv_2",
      resolution: { action: "use_synced" },
    });
  });
});
