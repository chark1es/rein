import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { McpRequest, McpSyncStatus, ResponseBody } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { serverStatus } from "./labels";
import {
  applyMcpEvent,
  getMcpState,
  resetMcpStore,
  resolveMcpSync,
  setMcpRequesterForTests,
} from "./store";

await ensureNamespaces(["library"]);

function status(patch: Partial<McpSyncStatus> = {}): McpSyncStatus {
  return {
    state: "synced",
    last_sync: "2026-12-11T10:00:00.000Z",
    message: null,
    waiting: 0,
    conflicts: [],
    fingerprint: null,
    awaiting_confirmation: false,
    waiting_on: [],
    accept_here: [],
    confirm_on: [],
    confirm: [],
    ...patch,
  };
}

beforeEach(() => {
  resetMcpStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  setMcpRequesterForTests(null);
});

describe("MCP sync (ADR-136)", () => {
  it("takes a sync notice and lists the servers again once it finished", async () => {
    const sent: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      sent.push(request);
      return Promise.resolve({ type: "mcp_servers", servers: [] } as ResponseBody);
    });
    applyMcpEvent({ type: "mcp_sync_changed", status: status({ state: "syncing" }) });
    expect(getMcpState().sync?.state).toBe("syncing");
    expect(sent).toHaveLength(0);
    applyMcpEvent({ type: "mcp_sync_changed", status: status({ waiting: 2 }) });
    expect(getMcpState().sync?.waiting).toBe(2);
    await Promise.resolve();
    expect(sent.map((request) => request.type)).toEqual(["list_servers"]);
  });

  it("settles a conflict with what the person chose", async () => {
    const sent: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      sent.push(request);
      if (request.type === "resolve_sync") {
        return Promise.resolve({ type: "mcp_sync_status", status: status() } as ResponseBody);
      }
      return Promise.resolve({ type: "mcp_servers", servers: [] } as ResponseBody);
    });
    const done = await resolveMcpSync("name_srv_1", { action: "keep_both", name: "linear-uv" });
    expect(done).toBe(true);
    expect(sent[0]).toEqual({
      type: "resolve_sync",
      conflict_id: "name_srv_1",
      resolution: { action: "keep_both", name: "linear-uv" },
    });
    expect(getMcpState().pending).toEqual({});
  });

  it("words a server waiting for its secrets", () => {
    const label = serverStatus({
      id: "srv_1",
      name: "github",
      transport: { type: "http", url: "https://example.test/mcp", header_keys: ["Authorization"] },
      tags: [],
      enabled: { by_harness: [], by_machine: [] },
      status: "waiting",
      tool_count: 0,
      last_error: null,
      runs_on: null,
      shared_to: [],
      imported_from: null,
      updated_at: "2026-12-11T10:00:00.000Z",
      apps_enabled: true,
      sync: { from_machine: "desk", waiting: true, held_back: false },
    });
    expect(label.tone).toBe("warn");
    expect(label.label).toBe("Waiting for secrets");
  });
});
