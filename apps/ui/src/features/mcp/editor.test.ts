import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type {
  McpRequest,
  McpServerView,
  McpTransportInput,
  McpTransportView,
  ResponseBody,
} from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { mcpServerChanged, transportChanged } from "./editor";
import {
  createMcpServer,
  getMcpState,
  loadMcpServers,
  resetMcpStore,
  setMcpEditsForTests,
  setMcpRequesterForTests,
  updateMcpServer,
} from "./store";

await ensureNamespaces(["library"]);

const STDIO: McpTransportView = {
  type: "stdio",
  command: "npx",
  args: ["-y", "@modelcontextprotocol/server-github"],
  cwd: null,
  env_keys: ["GITHUB_TOKEN"],
};

function view(patch: Partial<McpServerView> = {}): McpServerView {
  return {
    id: "srv_github",
    name: "github",
    transport: STDIO,
    tags: ["work"],
    enabled: { by_harness: [], by_machine: [] },
    status: "ready",
    tool_count: 3,
    last_error: null,
    runs_on: null,
    shared_to: [],
    imported_from: "user",
    updated_at: "2026-12-19T10:00:00.000Z",
    apps_enabled: true,
    revision: "rev_1",
    ...patch,
  };
}

function asView(transport: McpTransportInput): McpTransportView {
  const names = (transport.type === "stdio" ? transport.env : transport.headers) ?? [];
  const keys = names.map((secret) => secret.name).sort();
  return transport.type === "stdio"
    ? {
        type: "stdio",
        command: transport.command,
        args: transport.args ?? [],
        cwd: transport.cwd ?? null,
        env_keys: keys,
      }
    : { type: transport.type, url: transport.url, header_keys: keys };
}

function refuse(code: "conflict" | "not_found", message: string): Promise<ResponseBody> {
  return Promise.reject(new ReinRequestError(protoError(code, message, null)));
}

/**
 * A daemon with one registry. `edits` says whether it answers `create` and
 * `update` (a current daemon) or only `upsert` by name (an older one, whose
 * views carry no `revision`).
 */
function fakeDaemon(initial: McpServerView[], edits = true) {
  const shape = (entry: McpServerView): McpServerView => {
    if (edits) return entry;
    const { revision: _revision, ...older } = entry;
    return older;
  };
  let servers = initial.map(shape);
  let revision = 1;
  const requests: McpRequest[] = [];
  const respond = (request: McpRequest): Promise<ResponseBody> => {
    requests.push(request);
    switch (request.type) {
      case "list_servers":
        return Promise.resolve({ type: "mcp_servers", servers: servers.map(shape) });
      case "upsert": {
        const existing = servers.find((entry) => entry.name === request.input.name);
        revision += 1;
        const saved = shape(
          view({
            id: existing?.id ?? `srv_${request.input.name}`,
            name: request.input.name,
            transport: asView(request.input.transport),
            tags: request.input.tags,
            enabled: request.input.enabled,
            revision: `rev_${revision}`,
          }),
        );
        servers = [...servers.filter((entry) => entry.name !== saved.name), saved];
        return Promise.resolve({ type: "mcp_server", server: saved });
      }
      case "create": {
        const name = request.input.name.trim().toLowerCase();
        if (servers.some((entry) => entry.name === name)) return refuse("conflict", "taken");
        revision += 1;
        const saved = view({
          id: `srv_${name}_${revision}`,
          name,
          transport: asView(request.input.transport),
          tags: request.input.tags,
          enabled: request.input.enabled,
          revision: `rev_${revision}`,
        });
        servers = [...servers, saved];
        return Promise.resolve({ type: "mcp_server", server: saved });
      }
      case "update": {
        const existing = servers.find((entry) => entry.id === request.id);
        if (!existing) return refuse("not_found", "gone");
        if (
          existing.name !== request.expected.name ||
          JSON.stringify(existing.transport) !== JSON.stringify(request.expected.transport) ||
          (request.expected.revision !== undefined &&
            request.expected.revision !== existing.revision)
        ) {
          return refuse("conflict", "changed");
        }
        const name = request.patch.name ?? existing.name;
        if (servers.some((entry) => entry.name === name && entry.id !== existing.id)) {
          return refuse("conflict", "taken");
        }
        if (request.patch.transport) revision += 1;
        const saved: McpServerView = request.patch.transport
          ? {
              ...existing,
              name,
              transport: asView(request.patch.transport),
              revision: `rev_${revision}`,
            }
          : { ...existing, name };
        servers = servers.map((entry) => (entry.id === saved.id ? saved : entry));
        return Promise.resolve({ type: "mcp_server", server: saved });
      }
      default:
        throw new Error(`unexpected ${request.type}`);
    }
  };
  return {
    respond,
    requests,
    get servers() {
      return servers;
    },
    /** Another device or tab changes the registry. */
    elsewhere(next: (current: McpServerView[]) => McpServerView[]) {
      servers = next(servers).map(shape);
    },
  };
}

const NEW_COMMAND: McpTransportInput = {
  type: "stdio",
  command: "uvx",
  args: ["mcp-github"],
  cwd: null,
  env: [{ name: "GITHUB_TOKEN", value: null }],
};

beforeEach(() => {
  resetMcpStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  setMcpRequesterForTests(null);
  setMcpEditsForTests(null);
  vi.restoreAllMocks();
});

async function open(daemon: ReturnType<typeof fakeDaemon>, edits: boolean) {
  setMcpEditsForTests(edits);
  setMcpRequesterForTests(daemon.respond);
  await loadMcpServers({ force: true });
}

describe.each([
  ["a current daemon", true],
  ["an older daemon", false],
])("the MCP editor with %s", (_label, edits) => {
  it("never brings back a server removed elsewhere while the editor was open", async () => {
    const daemon = fakeDaemon([view()], edits);
    await open(daemon, edits);
    const base = getMcpState().servers[0] as McpServerView;

    daemon.elsewhere(() => []);
    const result = await updateMcpServer(base, { transport: NEW_COMMAND });

    expect(result).toEqual({ ok: false, reason: "gone" });
    expect(daemon.servers).toEqual([]);
    expect(daemon.requests.some((request) => request.type === "upsert")).toBe(false);
    expect(getMcpState().servers).toEqual([]);
  });

  it("does not point an old editor at a new server that took the name", async () => {
    const daemon = fakeDaemon([view()], edits);
    await open(daemon, edits);
    const base = getMcpState().servers[0] as McpServerView;

    daemon.elsewhere(() => [view({ id: "srv_other", revision: "rev_9" })]);
    const result = await updateMcpServer(base, { transport: NEW_COMMAND });

    expect(result).toEqual({ ok: false, reason: "gone" });
    expect(daemon.servers[0]?.transport).toEqual(STDIO);
  });

  it("refuses a save over a server reconfigured elsewhere and keeps that version", async () => {
    const elsewhere = { ...STDIO, command: "docker" };
    const daemon = fakeDaemon([view()], edits);
    await open(daemon, edits);
    const base = getMcpState().servers[0] as McpServerView;

    daemon.elsewhere((current) =>
      current.map((entry) => ({ ...entry, transport: elsewhere, revision: "rev_5" })),
    );
    const result = await updateMcpServer(base, { transport: NEW_COMMAND });

    expect(result).toEqual({ ok: false, reason: "changed" });
    expect(daemon.servers[0]?.transport).toEqual(elsewhere);
    // The list now shows the other version, so the editor can offer it.
    expect(getMcpState().servers[0]?.transport).toEqual(elsewhere);
  });

  it("keeps an enable switch flipped elsewhere while the editor was open", async () => {
    const daemon = fakeDaemon([view()], edits);
    await open(daemon, edits);
    const base = getMcpState().servers[0] as McpServerView;
    const off = { by_harness: [{ harness: "codex" as const, enabled: false }], by_machine: [] };

    daemon.elsewhere((current) => current.map((entry) => ({ ...entry, enabled: off })));
    const result = await updateMcpServer(base, { transport: NEW_COMMAND });

    expect(result.ok).toBe(true);
    expect(daemon.servers[0]?.enabled).toEqual(off);
    expect(daemon.servers[0]?.tags).toEqual(["work"]);
    expect(
      daemon.servers[0]?.transport.type === "stdio" && daemon.servers[0].transport.command,
    ).toBe("uvx");
  });

  it("refuses Add with a name already taken and replaces nothing", async () => {
    const daemon = fakeDaemon([view()], edits);
    await open(daemon, edits);

    const result = await createMcpServer({
      name: "GitHub",
      transport: { ...NEW_COMMAND, env: [{ name: "GITHUB_TOKEN", value: "x".repeat(8) }] },
      tags: [],
      enabled: { by_harness: [], by_machine: [] },
    });

    expect(result).toEqual({ ok: false, reason: "nameTaken" });
    expect(daemon.servers).toHaveLength(1);
    expect(daemon.servers[0]?.transport).toEqual(STDIO);
    expect(daemon.requests.some((request) => request.type === "upsert")).toBe(false);
  });

  it("writes nothing when Save is pressed on an unchanged form", async () => {
    const daemon = fakeDaemon([view()], edits);
    await open(daemon, edits);
    const base = getMcpState().servers[0] as McpServerView;

    const result = await updateMcpServer(base, { name: "GitHub" });

    expect(result.ok && result.server.id).toBe("srv_github");
    expect(
      daemon.requests.filter((request) => request.type === "update" || request.type === "upsert"),
    ).toEqual([]);
    expect(daemon.servers).toEqual([base]);
  });
});

describe("the MCP editor with a current daemon", () => {
  it("renames in place: same server, the old name gone", async () => {
    const daemon = fakeDaemon([view(), view({ id: "srv_linear", name: "linear" })]);
    await open(daemon, true);
    const base = getMcpState().servers[0] as McpServerView;

    const result = await updateMcpServer(base, { name: " GH " });

    expect(result.ok && result.server.id).toBe("srv_github");
    expect(getMcpState().servers.map((entry) => [entry.id, entry.name])).toEqual([
      ["srv_github", "gh"],
      ["srv_linear", "linear"],
    ]);
    const update = daemon.requests.find((request) => request.type === "update");
    // Only the changed field is sent: never tags or switches.
    expect(update).toEqual({
      type: "update",
      id: "srv_github",
      expected: { name: "github", transport: STDIO, revision: "rev_1" },
      patch: { name: "gh" },
    });
  });

  it("refuses a rename onto a taken name and leaves both servers", async () => {
    const linear = view({ id: "srv_linear", name: "linear", revision: "rev_7" });
    const daemon = fakeDaemon([view(), linear]);
    await open(daemon, true);
    const base = getMcpState().servers[0] as McpServerView;

    const result = await updateMcpServer(base, { name: "linear" });

    expect(result).toEqual({ ok: false, reason: "nameTaken" });
    expect(daemon.servers.map((entry) => entry.name)).toEqual(["github", "linear"]);
  });

  it("lets one of two editors opened on the same server save, and refuses the other", async () => {
    const daemon = fakeDaemon([view()]);
    await open(daemon, true);
    const base = getMcpState().servers[0] as McpServerView;

    const [first, second] = await Promise.all([
      updateMcpServer(base, { transport: NEW_COMMAND }),
      updateMcpServer(base, { transport: { ...NEW_COMMAND, command: "docker" } }),
    ]);

    expect(first.ok).toBe(true);
    expect(second).toEqual({ ok: false, reason: "changed" });
    expect(
      daemon.servers[0]?.transport.type === "stdio" && daemon.servers[0].transport.command,
    ).toBe("uvx");
  });

  it("says when a save failed for another reason, and changes nothing", async () => {
    const daemon = fakeDaemon([view()]);
    await open(daemon, true);
    const base = getMcpState().servers[0] as McpServerView;
    setMcpRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("internal", "disk full", null))),
    );

    expect(await updateMcpServer(base, { transport: NEW_COMMAND })).toEqual({
      ok: false,
      reason: "failed",
    });
    expect(daemon.servers[0]?.transport).toEqual(STDIO);
  });
});

describe("the MCP editor with an older daemon", () => {
  it("does not rename there: it would copy the server without its secrets", async () => {
    const daemon = fakeDaemon([view()]);
    await open(daemon, false);
    const base = getMcpState().servers[0] as McpServerView;

    const result = await updateMcpServer(base, { name: "gh" });

    expect(result).toEqual({ ok: false, reason: "failed" });
    expect(daemon.servers.map((entry) => entry.name)).toEqual(["github"]);
    expect(daemon.requests.some((request) => request.type === "upsert")).toBe(false);
  });
});

describe("editor helpers", () => {
  const unchanged: McpTransportInput = {
    type: "stdio",
    command: STDIO.command,
    args: STDIO.args,
    cwd: null,
    env: [{ name: "GITHUB_TOKEN", value: null }],
  };

  it("sends no transport for a form left alone", () => {
    expect(transportChanged(STDIO, unchanged)).toBe(false);
  });

  it("sends the transport when anything in it changed", () => {
    expect(transportChanged(STDIO, { ...unchanged, command: "uvx" })).toBe(true);
    expect(transportChanged(STDIO, { ...unchanged, args: ["-y"] })).toBe(true);
    expect(transportChanged(STDIO, { ...unchanged, cwd: "~/code" })).toBe(true);
    expect(transportChanged(STDIO, { ...unchanged, env: [] })).toBe(true);
    expect(
      transportChanged(STDIO, { ...unchanged, env: [{ name: "GITHUB_TOKEN", value: "v" }] }),
    ).toBe(true);
    expect(transportChanged(STDIO, { type: "http", url: "http://x", headers: [] })).toBe(true);
  });

  it("calls a server changed when its name, transport or revision moved", () => {
    const base = view();
    expect(mcpServerChanged(base, view({ status: "error", enabled: base.enabled }))).toBe(false);
    expect(mcpServerChanged(base, view({ name: "gh" }))).toBe(true);
    expect(mcpServerChanged(base, view({ revision: "rev_2" }))).toBe(true);
    expect(mcpServerChanged(base, view({ transport: { ...STDIO, cwd: "/tmp" } }))).toBe(true);
  });
});
