// @vitest-environment jsdom

import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  within,
} from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, McpRequest, McpServerView } from "@/gen";
import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { getState, setLibrarySelected, store } from "@/lib/store/appStore";
import { installPopupStubs, stubPhoneLayout } from "@/test/popups";
import { pauseBeforeConfirming } from "@/test/twoStep";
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

const readTool = {
  name: "linear__read",
  server: server.name,
  tool: "read",
  description: "Read issue",
  input_schema: {},
  read_only: true,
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
    hosts: {
      atlas: host("atlas"),
      orion: host("orion"),
      studio: host("studio"),
      host_42: { ...host("Office Mac"), host_id: "host_42" },
    },
  });
  setLibrarySelected("");
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  stubPhoneLayout(false);
  setMcpRequesterForTests(null);
});

async function show(count = 2, first = server) {
  const requests: McpRequest[] = [];
  const servers = Array.from({ length: count }, (_, i) =>
    i ? { ...server, name: `docs-${i}`, id: `docs-${i}` } : first,
  );
  setMcpRequesterForTests(async (request) => {
    requests.push(request);
    if (request.type === "share" || request.type === "set_enabled")
      return { type: "mcp_server", server };
    if (request.type === "list_tools")
      return {
        type: "mcp_tools",
        server: server.name,
        tools: [readTool],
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
  it("takes Escape before the global Settings shortcut, which handles the next Escape", async () => {
    const route = { kind: "placeholder", surface: "library", path: "/library" } as const;
    store.setState({ ...getState(), ui: { ...getState().ui, route } });
    renderHook(useKeyboardShortcuts);
    await show();
    const row = screen.getByRole("button", { name: /^linear/ });
    fireEvent.click(row);
    fireEvent.keyDown(screen.getByRole("button", { name: "Edit" }), { key: "Escape" });
    expect(row.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(row);
    expect(getState().ui.route).toEqual(route);
    fireEvent.keyDown(row, { key: "Escape" });
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });
  it.each(["Add MCP server", "Import"])(
    "opens and scrolls to the new row after %s",
    async (action) => {
      await show(10);
      const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
      const added = { ...server, id: "srv-2", name: "zulu" };
      setMcpRequesterForTests(async (request) => {
        if (request.type === "import")
          return {
            type: "mcp_import_preview",
            preview: {
              harness: request.harness,
              origins: [],
              selective: true,
              conflicts: [],
              candidates:
                request.harness === "codex"
                  ? [
                      {
                        name: added.name,
                        transport: added.transport,
                        origin: "config.toml",
                        existing: false,
                      },
                    ]
                  : [],
            },
          };
        if (request.type === "list_servers") return { type: "mcp_servers", servers: [server] };
        if (request.type === "upsert") return { type: "mcp_server", server: added };
        if (request.type === "apply_import") return { type: "mcp_servers", servers: [added] };
        throw new Error(request.type);
      });
      fireEvent.change(screen.getByRole("searchbox"), { target: { value: "docs-1" } });
      fireEvent.click(screen.getByRole("button", { name: action }));
      const dialog = within(await screen.findByRole("dialog"));
      if (action === "Add MCP server") {
        fireEvent.change(dialog.getByLabelText("Name"), { target: { value: "Zulu" } });
        fireEvent.change(dialog.getByLabelText("Command"), { target: { value: "mcp-linear" } });
        fireEvent.click(dialog.getByRole("button", { name: "Add server" }));
      } else {
        fireEvent.click(await dialog.findByRole("button", { name: "Import 1 server" }));
      }
      const row = await screen.findByRole("button", { name: /^zulu/ });
      expect(row.getAttribute("aria-expanded")).toBe("true");
      expect(scroll.mock.contexts).toContain(row.closest("li"));
    },
  );
  it("marks the local computer off without changing its saved harness choices", async () => {
    await show(1, {
      ...server,
      enabled: { ...server.enabled, by_machine: [{ machine: "atlas", enabled: false }] },
    });
    fireEvent.click(screen.getByText("linear"));
    expect(screen.getByText("Off on atlas")).toBeTruthy();
    const codex = screen.getByRole("switch", { name: /for Codex/, description: "Off on atlas" });
    expect(codex.getAttribute("aria-checked")).toBe("true");
    expect(
      screen.getByRole("switch", { name: /for Claude Code/ }).getAttribute("aria-checked"),
    ).toBe("false");
    await act(async () =>
      fireEvent.click(screen.getByRole("switch", { name: "Use linear on atlas" })),
    );
    expect(screen.queryByText("Off on atlas")).toBeNull();
    expect(codex.getAttribute("aria-checked")).toBe("true");
  });
  it.each(["remote", "error"] as const)(
    "names the owner on a collapsed %s share",
    async (status) => {
      await show(1, {
        ...server,
        status,
        runs_on: "host_42",
        shared_to: [],
        transport: { type: "http", url: "rein-remote://host_42/linear", header_keys: [] },
      });
      const row = screen.getByRole("button", { name: /^linear/, expanded: false });
      expect(row.textContent).not.toContain("host_42");
      expect(within(row).getByText(/HTTP · from Office Mac/)).toBeTruthy();
      expect(
        within(row).getByText(status === "remote" ? "Shared from Office Mac" : "Unreachable"),
      ).toBeTruthy();
    },
  );
  it("distinguishes the Spanish unshare confirmation from the first click", async () => {
    await setLocalePreference("es");
    try {
      await show();
      fireEvent.click(screen.getByText("linear"));
      fireEvent.click(screen.getByRole("button", { name: "Dejar de compartir" }));
      expect(screen.getByRole("button", { name: "Confirmar: dejar de compartir" })).toBeTruthy();
    } finally {
      await act(async () => setLocalePreference("en"));
    }
  });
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
  it("discards discovery, arguments and the result after saving a new endpoint under the same id", async () => {
    const staging: McpServerView = {
      ...server,
      transport: { type: "http", url: "https://staging.test", header_keys: [] },
    };
    const requests = await show(1, staging);
    fireEvent.click(screen.getByText("linear"));
    fireEvent.click(screen.getByRole("button", { name: "Test" }));
    fireEvent.click(await screen.findByText("Read issue"));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: '{"issue":42}' } });
    fireEvent.click(screen.getByRole("button", { name: "Test call" }));
    expect(await screen.findByText(/Issue found/)).toBeTruthy();

    const production = "https://production.test";
    setMcpRequesterForTests(async (request) => {
      requests.push(request);
      if (request.type === "list_servers") return { type: "mcp_servers", servers: [staging] };
      if (request.type === "upsert" && request.input.transport.type === "http") {
        return {
          type: "mcp_server",
          server: {
            ...staging,
            updated_at: "2026-12-12T10:00:00.000Z",
            transport: { type: "http", url: request.input.transport.url, header_keys: [] },
          },
        };
      }
      if (request.type === "list_tools")
        return {
          type: "mcp_tools",
          server: server.name,
          tools: [{ ...readTool, description: "Production issue" }],
        };
      throw new Error(request.type);
    });
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    const dialog = within(await screen.findByRole("dialog"));
    fireEvent.change(dialog.getByDisplayValue("https://staging.test"), {
      target: { value: production },
    });
    fireEvent.click(dialog.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByText(production)).toBeTruthy();
    expect(screen.queryByText("Read issue")).toBeNull();
    expect(requests.filter((r) => r.type === "list_tools")).toHaveLength(1);
    fireEvent.click(await screen.findByRole("button", { name: "Test", expanded: false }));
    expect(await screen.findByText("Production issue")).toBeTruthy();
    expect(screen.queryByText(/Issue found/)).toBeNull();
    expect(screen.getByDisplayValue("{}")).toBeTruthy();
    const call = screen.getByRole("button", { name: "Test call" });
    expect(call.hasAttribute("disabled")).toBe(true);
    fireEvent.click(screen.getByText("Production issue"));
    expect(call.hasAttribute("disabled")).toBe(false);
    expect(requests.filter((r) => r.type === "list_tools")).toHaveLength(2);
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
    expect(screen.getByText("orion loses linear at once.")).toBeTruthy();
    // The second half of a double tap is not a confirmation.
    fireEvent.click(screen.getByRole("button", { name: "Confirm unshare" }));
    expect(requests.some((r) => r.type === "unshare")).toBe(false);
    await pauseBeforeConfirming();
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
