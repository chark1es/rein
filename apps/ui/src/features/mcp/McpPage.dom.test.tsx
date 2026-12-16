// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import type { HostSummary, McpRequest, McpServerView } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, setLibrarySelected, store } from "@/lib/store/appStore";
import { installPopupStubs, stubPhoneLayout } from "@/test/popups";
import { McpPage } from "./McpPage";
import { loadMcpServers, resetMcpStore, setMcpRequesterForTests } from "./store";

await ensureNamespaces(["dialogs", "library", "settings"]);

const server: McpServerView = {
  id: "srv-1",
  name: "linear",
  status: "ready",
  tool_count: 1,
  tags: [],
  last_error: null,
  transport: { type: "stdio", command: "mcp-linear", args: [], cwd: null, env_keys: [] },
  enabled: { by_machine: [], by_harness: [{ harness: "claude_code", enabled: false }] },
  runs_on: null,
  shared_to: ["orion"],
  imported_from: null,
  updated_at: "2026-12-11T10:00:00.000Z",
  apps_enabled: true,
};

beforeAll(installPopupStubs);
beforeEach(() => {
  resetMcpStore();
  const host = (name: string): HostSummary => ({
    host_id: name,
    name,
    platform: "linux",
    online: true,
    last_seen: server.updated_at,
    harnesses: [],
    latency_ms: null,
    path: null,
    enabled: true,
  });
  store.setState({
    ...getState(),
    localHostId: "atlas",
    hosts: { atlas: host("atlas"), orion: host("orion"), studio: host("studio") },
  });
  setLibrarySelected("");
});
afterEach(() => {
  cleanup();
  stubPhoneLayout(false);
  setMcpRequesterForTests(null);
});

async function show(count = 2) {
  const requests: McpRequest[] = [];
  const servers = Array.from({ length: count }, (_, i) =>
    i ? { ...server, name: `docs-${i}`, id: `docs-${i}` } : server,
  );
  setMcpRequesterForTests(async (request) => {
    requests.push(request);
    if (request.type === "share" || request.type === "set_enabled")
      return { type: "mcp_server", server };
    if (request.type === "list_tools")
      return {
        type: "mcp_tools",
        server: server.name,
        tools: [
          {
            name: "linear__read",
            server: server.name,
            tool: "read",
            description: "Read issue",
            input_schema: {},
            read_only: true,
          },
        ],
      };
    if (request.type === "test_call")
      return {
        type: "mcp_call",
        result: { content: "Issue found", duration_ms: 1n, is_error: false, truncated: false },
      };
    return { type: "mcp_servers", servers };
  });
  await loadMcpServers();
  render(<McpPage />);
  return requests;
}

describe("MCP servers in Settings", () => {
  it.each([false, true])(
    "keeps Add and Import in the list, with inline actions and Escape (phone %s)",
    async (phone) => {
      stubPhoneLayout(phone);
      await show();
      const main = within(screen.getByRole("main", { name: "MCP servers" }));
      expect(main.getByRole("button", { name: "Add MCP server" })).toBeTruthy();
      expect(main.getByRole("button", { name: "Import" })).toBeTruthy();
      expect(main.queryByRole("searchbox")).toBeNull();
      const row = main.getByRole("button", { name: /^linear/, expanded: false });
      fireEvent.click(row);
      expect(row.getAttribute("aria-expanded")).toBe("true");
      expect(main.getByText("docs-1")).toBeTruthy();
      expect(main.getByText("Where it runs")).toBeTruthy();
      expect(main.queryByRole("button", { name: "Server actions" })).toBeNull();
      expect(document.querySelector('[aria-haspopup="menu"],select,[role="combobox"]')).toBeNull();
      for (const name of ["Test", "Edit", "Share", "Remove", "View tools"])
        expect(main.getByRole("button", { name })).toBeTruthy();
      fireEvent.keyDown(main.getByRole("button", { name: "Edit" }), { key: "Escape" });
      expect(row.getAttribute("aria-expanded")).toBe("false");
      expect(document.activeElement).toBe(row);
      expect(main.queryByText("Where it runs")).toBeNull();
    },
  );
  it("filters a large list and opens a Settings search hit even when filtered out", async () => {
    await show(32);
    expect(screen.getAllByRole("button", { expanded: false })).toHaveLength(32);
    const search = screen.getByRole("searchbox");
    fireEvent.change(search, { target: { value: " DOCS-31 " } });
    expect(screen.getByText("docs-31")).toBeTruthy();
    expect(screen.queryByText("linear")).toBeNull();
    fireEvent.change(search, { target: { value: "unknown" } });
    expect(screen.getByText("No matching servers")).toBeTruthy();
    act(() => setLibrarySelected("linear"));
    expect(screen.getByRole("button", { name: /^linear/, expanded: true })).toBeTruthy();
  });
  it("writes the computer and harness overrides separately, even with Claude Code off", async () => {
    const requests = await show();
    fireEvent.click(screen.getByText("linear"));
    for (const [label, machine, harness] of [
      [/linear on atlas/, "atlas", null],
      [/linear for Codex on atlas/, null, "codex"],
      [/linear on orion/, "orion", null],
    ] as const) {
      const toggle = screen.getByRole("switch", { name: label });
      expect(toggle.getAttribute("aria-checked")).toBe("true");
      await act(async () => fireEvent.click(toggle));
      expect(requests).toContainEqual({
        type: "set_enabled",
        name: "linear",
        machine,
        harness,
        enabled: false,
      });
    }
  });
  it("loads tools on demand and only calls one after an explicit test", async () => {
    const requests = await show();
    fireEvent.click(screen.getByText("linear"));
    expect(requests.some((r) => r.type === "list_tools")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "View tools" }));
    expect(await screen.findByText("Read issue")).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Test" }));
    fireEvent.click(await screen.findByText("Read issue"));
    expect(requests.some((r) => r.type === "test_call")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Test call" }));
    expect(await screen.findByText(/Issue found/)).toBeTruthy();
    expect(requests).toContainEqual({
      type: "test_call",
      name: "linear",
      tool: "read",
      arguments: {},
    });
  });
  it("offers the other computers directly and sends the selected sharing policy", async () => {
    const requests = await show();
    fireEvent.click(screen.getByText("linear"));
    fireEvent.click(screen.getByRole("button", { name: "Share" }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.queryByRole("combobox")).toBeNull();
    expect(dialog.queryByRole("radio", { name: "atlas" })).toBeNull();
    fireEvent.click(dialog.getByRole("radio", { name: "studio" }));
    fireEvent.click(dialog.getByRole("checkbox"));
    await act(async () => {
      fireEvent.click(dialog.getByRole("button", { name: "Share" }));
    });
    expect(requests).toContainEqual({
      type: "share",
      name: "linear",
      to_machine: "studio",
      policy: { allowed_devices: null, allowed_tools: null, confirm_all: true, confirm_tools: [] },
    });
  });
  it("confirms a specific computer before revoking its share", async () => {
    const requests = await show();
    fireEvent.click(screen.getByText("linear"));
    fireEvent.click(screen.getByRole("button", { name: "Unshare" }));
    expect(requests.some((r) => r.type === "unshare")).toBe(false);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Confirm unshare" }));
    });
    expect(requests).toContainEqual({ type: "unshare", name: "linear", machine: "orion" });
  });
  it("still asks before removal", async () => {
    const requests = await show();
    fireEvent.click(screen.getByText("linear"));
    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(requests.some((r) => r.type === "remove")).toBe(false);
  });
});
