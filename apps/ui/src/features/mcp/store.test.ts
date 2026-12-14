import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { McpRequest, McpServerView, ResponseBody } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { lastToast } from "@/test/toasts";
import { CONFLICT_CHOICES, conflictResolution } from "./labels";
import {
  applyMcpEvent,
  applyMcpImport,
  detectedNewServers,
  detectMcpImports,
  getMcpState,
  loadMcpServers,
  removeMcpServer,
  resetMcpStore,
  setMcpAppsEnabled,
  setMcpEnabled,
  setMcpRequesterForTests,
} from "./store";

await ensureNamespaces(["library"]);

function server(patch: Partial<McpServerView> = {}): McpServerView {
  return {
    id: "srv_1",
    name: "playwright",
    transport: {
      type: "stdio",
      command: "npx",
      args: ["-y", "@playwright/mcp"],
      cwd: null,
      env_keys: ["GITHUB_TOKEN"],
    },
    tags: [],
    enabled: { by_harness: [{ harness: "claude_code", enabled: true }], by_machine: [] },
    status: "ready",
    tool_count: 5,
    last_error: null,
    runs_on: null,
    shared_to: [],
    imported_from: "user",
    updated_at: "2026-11-13T10:00:00.000Z",
    apps_enabled: true,
    ...patch,
  };
}

function ok(response: ResponseBody): Promise<ResponseBody> {
  return Promise.resolve(response);
}

beforeEach(() => {
  resetMcpStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  setMcpRequesterForTests(null);
  vi.restoreAllMocks();
});

describe("MCP store", () => {
  it("adds imported servers to the list instead of replacing it", async () => {
    setMcpRequesterForTests(() => ok({ type: "mcp_servers", servers: [server()] }));
    await loadMcpServers({ force: true });
    const requests: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      requests.push(request);
      return ok({ type: "mcp_servers", servers: [server({ id: "srv_2", name: "github" })] });
    });

    expect(await applyMcpImport("codex", null, ["github"])).toEqual(["github"]);

    expect(requests).toEqual([
      { type: "apply_import", harness: "codex", workspace: null, names: ["github"] },
    ]);
    expect(getMcpState().servers.map((entry) => entry.name)).toEqual(["github", "playwright"]);
  });

  it("reloads the list when an import fails part way", async () => {
    setMcpRequesterForTests((request) =>
      request.type === "apply_import"
        ? Promise.reject(new ReinRequestError(protoError("internal", "disk full", null)))
        : ok({ type: "mcp_servers", servers: [server({ name: "github" })] }),
    );

    expect(await applyMcpImport("codex", null, ["github", "linear"])).toBeNull();

    await vi.waitFor(() =>
      expect(getMcpState().servers.map((entry) => entry.name)).toEqual(["github"]),
    );
  });

  it("detects every harness and counts a name found twice once", async () => {
    setMcpRequesterForTests((request) => {
      if (request.type !== "import") throw new Error(request.type);
      if (request.harness === "antigravity") {
        return Promise.reject(new ReinRequestError(protoError("internal", "bad json", null)));
      }
      const fresh = request.harness === "opencode" ? [] : ["github"];
      return ok({
        type: "mcp_import_preview",
        preview: {
          harness: request.harness,
          origins: [],
          candidates: fresh.map((name) => ({
            name,
            transport: server().transport,
            origin: "~/x.json",
            existing: false,
          })),
          conflicts: [],
          selective: true,
        },
      });
    });

    const scans = await detectMcpImports(null);

    expect(scans.map((scan) => scan.harness)).toEqual([
      "claude_code",
      "codex",
      "opencode",
      "antigravity",
    ]);
    // One unreadable file is reported in its own row, not thrown.
    expect(scans[3]?.error).toBe("bad json");
    expect(detectedNewServers(scans)).toEqual({ count: 1, harnesses: ["claude_code", "codex"] });
  });

  it("keeps a failed list's error as sent and names the request as a kind", async () => {
    setMcpRequesterForTests(() =>
      Promise.reject(
        new ReinRequestError(protoError("internal", "hub is restarting", "Try again shortly.")),
      ),
    );

    await loadMcpServers();

    // The page words the request (`library:errors.actions.listServers`), so
    // the message is not rewritten in the language active when it failed.
    expect(getMcpState().error).toEqual({
      code: "internal",
      message: "hub is restarting",
      hint: "Try again shortly.",
    });
    expect(getMcpState().errorAction).toBe("listServers");
    expect(getMcpState().loading).toBe(false);

    setMcpRequesterForTests(() => ok({ type: "mcp_servers", servers: [] }));
    await loadMcpServers({ force: true });
    expect(getMcpState().error).toBeNull();
    expect(getMcpState().errorAction).toBeNull();
  });

  it("loads and sorts servers", async () => {
    setMcpRequesterForTests(() =>
      ok({
        type: "mcp_servers",
        servers: [server({ id: "srv_2", name: "sentry" }), server()],
      }),
    );
    await loadMcpServers();
    expect(getMcpState().servers.map((entry) => entry.name)).toEqual(["playwright", "sentry"]);
    expect(getMcpState().checkedAt).not.toBeNull();
  });

  it("moves a harness switch before the daemon answers", async () => {
    resetMcpStore();
    setMcpRequesterForTests(() => ok({ type: "mcp_servers", servers: [server()] }));
    await loadMcpServers();

    const gate: { release?: () => void } = {};
    setMcpRequesterForTests(
      () =>
        new Promise((resolve) => {
          gate.release = () =>
            resolve({
              type: "mcp_server",
              server: server({
                enabled: {
                  by_harness: [{ harness: "codex", enabled: false }],
                  by_machine: [],
                },
              }),
            });
        }),
    );

    const pending = setMcpEnabled("playwright", { harness: "codex" }, false);
    const optimistic = getMcpState().servers[0]?.enabled.by_harness.find(
      (entry) => entry.harness === "codex",
    );
    expect(optimistic?.enabled).toBe(false);
    expect(getMcpState().pending["playwright:toggle:codex"]).toBe(true);

    gate.release?.();
    await pending;
    expect(
      getMcpState().servers[0]?.enabled.by_harness.find((entry) => entry.harness === "codex")
        ?.enabled,
    ).toBe(false);
    expect(getMcpState().pending["playwright:toggle:codex"]).toBeUndefined();
  });

  it("rolls a rejected toggle back and explains what happened", async () => {
    setMcpRequesterForTests(() => ok({ type: "mcp_servers", servers: [server()] }));
    await loadMcpServers();
    setMcpRequesterForTests(() =>
      Promise.reject(
        new ReinRequestError(protoError("internal", "The hub did not answer.", "Try again.")),
      ),
    );

    const result = await setMcpEnabled("playwright", { harness: "claude_code" }, false);

    expect(result).toBe(false);
    expect(
      getMcpState().servers[0]?.enabled.by_harness.find((entry) => entry.harness === "claude_code")
        ?.enabled,
    ).toBe(true);
    const toast = lastToast();
    expect(toast?.title).toBe("Couldn't turn off playwright.");
    expect(toast?.description).toContain("The switch is back where it was");
  });

  it("turns a server's apps off on this computer and back on a refusal (ADR-149)", async () => {
    setMcpRequesterForTests(() => ok({ type: "mcp_servers", servers: [server()] }));
    await loadMcpServers();
    const sent: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      sent.push(request);
      return ok({ type: "mcp_server", server: server({ apps_enabled: false }) });
    });
    expect(await setMcpAppsEnabled("playwright", false)).toBe(true);
    expect(sent).toEqual([{ type: "set_apps_enabled", name: "playwright", enabled: false }]);
    expect(getMcpState().servers[0]?.apps_enabled).toBe(false);

    setMcpRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("internal", "The hub did not answer.", null))),
    );
    expect(await setMcpAppsEnabled("playwright", true)).toBe(false);
    expect(getMcpState().servers[0]?.apps_enabled).toBe(false);
    expect(lastToast()?.title).toBe("Couldn’t change playwright’s apps");
    expect(getMcpState().pending["playwright:apps"]).toBeUndefined();
  });

  it("words a failure toast in the active language, the daemon's text as sent", async () => {
    setMcpRequesterForTests(() => ok({ type: "mcp_servers", servers: [server()] }));
    await loadMcpServers();
    setMcpRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("conflict", "In use.", "Stop it first."))),
    );
    await setLocalePreference("ja");
    try {
      await removeMcpServer("playwright");
      const toast = lastToast();
      expect(toast?.title).toBe("playwright を削除できませんでした。");
      expect(toast?.description).toBe("In use. サーバーは設定されたままです。Stop it first.");
    } finally {
      await setLocalePreference("system");
    }
  });

  it("restores a server when removal fails", async () => {
    setMcpRequesterForTests(() => ok({ type: "mcp_servers", servers: [server()] }));
    await loadMcpServers();
    setMcpRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("conflict", "In use.", null))),
    );

    const removed = await removeMcpServer("playwright");

    expect(removed).toBe(false);
    expect(getMcpState().servers.map((entry) => entry.name)).toEqual(["playwright"]);
    expect(lastToast()?.description).toContain("still configured");
  });

  it("keeps live tool calls newest first and capped", () => {
    for (let index = 0; index < 42; index += 1) {
      applyMcpEvent({
        type: "mcp_tool_called",
        server: "playwright",
        tool: "open_page",
        qualified_name: "playwright__open_page",
        caller: { kind: "client" },
        ok: true,
        duration_ms: BigInt(index) as unknown as bigint,
        error: null,
        at: new Date(2026, 10, 13, 10, 0, index).toISOString(),
      });
    }
    const activity = getMcpState().activity;
    expect(activity).toHaveLength(40);
    expect(activity[0]?.durationMs).toBe(41);
  });

  it("does not send a toggle before the list arrives", async () => {
    const requests: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      requests.push(request);
      return ok({ type: "mcp_servers", servers: [] });
    });
    expect(await setMcpEnabled("missing", { harness: "codex" }, false)).toBe(false);
    expect(requests).toHaveLength(0);
  });
});

describe("conflict resolution", () => {
  it("lists the four choices the popover offers", () => {
    expect(CONFLICT_CHOICES.map((choice) => choice.value)).toEqual([
      "keep_mine",
      "use_theirs",
      "rename",
      "skip",
    ]);
  });

  it("maps each choice to the typed request", () => {
    expect(conflictResolution("keep_mine", "")).toEqual({ action: "keep_mine" });
    expect(conflictResolution("use_theirs", "ignored")).toEqual({ action: "use_theirs" });
    expect(conflictResolution("skip", "")).toEqual({ action: "skip" });
    expect(conflictResolution("rename", "  playwright-2 ")).toEqual({
      action: "rename",
      name: "playwright-2",
    });
  });

  it("holds a rename back until it has a name", () => {
    expect(conflictResolution("rename", "   ")).toBeNull();
  });
});
