// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { McpRequest, McpServerView, McpServerWait, ResponseBody } from "@/gen";

const mock = vi.hoisted(() => ({
  /** The app runs on the computer whose daemon it talks to. */
  local: true,
  app: {
    connection: { status: "online" },
    localHostId: "atlas" as string | null,
    hosts: { atlas: { name: "atlas", online: true } } as Record<string, unknown>,
    ui: { layout: { librarySelected: "linear" } },
  },
}));

vi.mock("@/features/remote/computerSignIn", () => ({
  attachedToLocalDaemon: () => mock.local,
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

import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { McpPage } from "./McpPage";
import { applyMcpEvent, loadMcpServers, resetMcpStore, setMcpRequesterForTests } from "./store";

await ensureNamespaces(["dialogs", "library", "settings"]);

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
  apps_enabled: true,
  sync: { from_machine: "desk", waiting: true, held_back: false },
};

/** `waiting`, with what its revision waits on (review round 8). */
function waitingFor(wait: Partial<McpServerWait>): McpServerView {
  return {
    ...waiting,
    sync: {
      from_machine: "desk",
      waiting: true,
      held_back: false,
      wait: { accept_here: [], confirm_on: [], waiting_on: [], ...wait },
    },
  };
}

/** The waiting server's banner. */
function banner(): string {
  const found = screen
    .getAllByRole("status")
    .map((node) => node.textContent ?? "")
    .filter((text) => text.startsWith("Waiting for secrets"));
  expect(found.length).toBeGreaterThan(0);
  return found.join("\n");
}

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
          fingerprint: null,
          awaiting_confirmation: false,
          waiting_on: [],
          accept_here: [],
          confirm_on: [],
          confirm: [],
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

    fireEvent.click(screen.getByRole("button", { name: "Keep both versions of github" }));
    expect(main.contains(screen.getByDisplayValue("github-2"))).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByDisplayValue("github-2")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Use the synced one" }));
    await act(async () => undefined);
    expect(sent).toContainEqual({
      type: "resolve_sync",
      conflict_id: "name_srv_2",
      resolution: { action: "use_synced" },
    });
  });
});

describe("confirming another computer for MCP secrets (ADR-136)", () => {
  const asking = {
    state: "synced" as const,
    last_sync: new Date().toISOString(),
    message: null,
    waiting: 0,
    conflicts: [],
    fingerprint: "3F2A 91C0 7BDE 1144 09AF",
    awaiting_confirmation: false,
    waiting_on: [],
    accept_here: [],
    confirm_on: [],
    confirm: [
      {
        device_id: "dev_studio",
        name: "studio",
        fingerprint: "7C1E 40A9 D35B 8F02 6E7D",
        ask: "send" as const,
        key_changed: false,
      },
    ],
  };

  it("asks with the other computer's fingerprint and sends what the person saw", async () => {
    mock.local = true;
    const sent: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      sent.push(request);
      if (request.type === "confirm_sync_machine") {
        return Promise.resolve({
          type: "mcp_sync_status",
          status: { ...asking, confirm: [] },
        } as ResponseBody);
      }
      return Promise.resolve({ type: "mcp_servers", servers: [waiting] } as ResponseBody);
    });
    await loadMcpServers();
    render(<McpPage />);
    act(() => applyMcpEvent({ type: "mcp_sync_changed", status: asking }));
    const text = screen.getByRole("main").textContent ?? "";
    expect(text).toContain(
      "Trust studio with end-to-end data (MCP secrets, memory, instructions)?",
    );
    expect(text).toContain("7C1E 40A9 D35B 8F02 6E7D");
    // This computer's own key, for the other screen.
    expect(text).toContain("3F2A 91C0 7BDE 1144 09AF");

    fireEvent.click(screen.getByRole("button", { name: "Trust" }));
    await act(async () => undefined);
    expect(sent).toContainEqual({
      type: "confirm_sync_machine",
      device_id: "dev_studio",
      fingerprint: "7C1E 40A9 D35B 8F02 6E7D",
      send: true,
    });
    expect(
      screen.queryByText("Trust studio with end-to-end data (MCP secrets, memory, instructions)?"),
    ).toBeNull();
  });

  it("only this computer's own app can answer; elsewhere it says so", async () => {
    mock.local = false;
    setMcpRequesterForTests(() =>
      Promise.resolve({ type: "mcp_servers", servers: [waiting] } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() => applyMcpEvent({ type: "mcp_sync_changed", status: asking }));
    expect(screen.queryByRole("button", { name: "Trust" })).toBeNull();
    expect(screen.getByRole("main").textContent ?? "").toContain(
      "Answer this in the rein app on this computer.",
    );
    mock.local = true;
  });

  it("a computer that confirmed this one asks to be accepted here, and the wait names it", async () => {
    mock.local = true;
    const sent: McpRequest[] = [];
    const accepting = {
      ...asking,
      waiting: 1,
      accept_here: ["desk"],
      confirm: [
        {
          device_id: "dev_desk",
          name: "desk",
          fingerprint: "A41D 0E77 5C2B 93F0 18D6",
          ask: "accept" as const,
          key_changed: true,
        },
      ],
    };
    setMcpRequesterForTests((request) => {
      sent.push(request);
      return Promise.resolve({
        type: "mcp_servers",
        servers: [waitingFor({ accept_here: ["desk"] })],
      } as ResponseBody);
    });
    await loadMcpServers();
    render(<McpPage />);
    act(() => applyMcpEvent({ type: "mcp_sync_changed", status: accepting }));
    const text = screen.getByRole("main").textContent ?? "";
    expect(text).toContain(
      "desk trusts this computer. Trust it back with end-to-end data (MCP secrets, memory, instructions)?",
    );
    expect(text).not.toContain(
      "Trust desk with end-to-end data (MCP secrets, memory, instructions)?",
    );
    expect(text).toContain("Its key changed since you confirmed it here.");
    expect(text).toContain("Waiting for secrets — accept desk on this computer, above.");
    expect(text).toContain("accept desk here");
    fireEvent.click(screen.getByRole("button", { name: "Trust back" }));
    await act(async () => undefined);
    expect(sent).toContainEqual({
      type: "confirm_sync_machine",
      device_id: "dev_desk",
      fingerprint: "A41D 0E77 5C2B 93F0 18D6",
      send: true,
    });
  });

  it("a computer that confirmed another first says to accept it there", async () => {
    setMcpRequesterForTests(() =>
      Promise.resolve({
        type: "mcp_servers",
        servers: [waitingFor({ confirm_on: ["desk"] })],
      } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() =>
      applyMcpEvent({
        type: "mcp_sync_changed",
        status: {
          ...asking,
          waiting: 1,
          awaiting_confirmation: true,
          confirm_on: ["desk"],
          confirm: [],
        },
      }),
    );
    const text = screen.getByRole("main").textContent ?? "";
    expect(text).toContain("Waiting for secrets — accept this computer on desk");
    expect(text).not.toContain("confirm this computer on one of your others");
  });

  it("a computer nobody confirmed yet says where to confirm it, with its fingerprint", async () => {
    setMcpRequesterForTests(() =>
      Promise.resolve({ type: "mcp_servers", servers: [waiting] } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() =>
      applyMcpEvent({
        type: "mcp_sync_changed",
        status: { ...asking, waiting: 1, awaiting_confirmation: true, confirm: [] },
      }),
    );
    const text = screen.getByRole("main").textContent ?? "";
    expect(text).toContain("Waiting for secrets — confirm this computer on one of your others");
    expect(text).toContain("3F2A 91C0 7BDE 1144 09AF");
  });
});

describe("a computer that waits on the computers that confirmed it (ADR-136 rule 3)", () => {
  it("names them on the waiting server and the sync line", async () => {
    setMcpRequesterForTests(() =>
      Promise.resolve({
        type: "mcp_servers",
        servers: [waitingFor({ waiting_on: ["desk", "studio"] })],
      } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() =>
      applyMcpEvent({
        type: "mcp_sync_changed",
        status: {
          state: "synced",
          last_sync: null,
          message: null,
          waiting: 1,
          conflicts: [],
          fingerprint: null,
          awaiting_confirmation: false,
          waiting_on: ["desk", "studio"],
          accept_here: [],
          confirm_on: [],
          confirm: [],
        },
      }),
    );
    const text = screen.getByRole("main").textContent ?? "";
    expect(text).toContain("Waiting for secrets — needs desk or studio online.");
    expect(text).toContain("needs desk or studio online");
    expect(text).not.toContain("confirm this computer on one of your others");
  });
});

describe("a waiting server names who holds its revision (review round 8)", () => {
  const status = {
    state: "synced" as const,
    last_sync: null,
    message: null,
    waiting: 1,
    conflicts: [],
    fingerprint: null,
    awaiting_confirmation: false,
    // Account-wide: desk is confirmed both ways, so the sync line says it
    // needs to come online.
    waiting_on: ["desk"],
    accept_here: [],
    confirm_on: ["studio"],
    confirm: [],
  };

  it("says to accept this computer on the computer that holds it, not to wait for another", async () => {
    setMcpRequesterForTests(() =>
      Promise.resolve({
        type: "mcp_servers",
        servers: [waitingFor({ confirm_on: ["studio"] })],
      } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() => applyMcpEvent({ type: "mcp_sync_changed", status }));
    const text = banner();
    expect(text).toContain("Waiting for secrets — accept this computer on studio.");
    expect(text).not.toContain("desk");
  });

  it("asks to accept several computers in words that fit more than one", async () => {
    setMcpRequesterForTests(() =>
      Promise.resolve({
        type: "mcp_servers",
        servers: [waitingFor({ accept_here: ["desk", "studio"] })],
      } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() => applyMcpEvent({ type: "mcp_sync_changed", status }));
    expect(banner()).toContain(
      "Waiting for secrets — accept desk or studio on this computer, above. The secrets arrive once you do.",
    );
  });

  it("in Japanese, a changed key is that computer's, not this one's", async () => {
    await setLocalePreference("ja");
    try {
      setMcpRequesterForTests(() =>
        Promise.resolve({ type: "mcp_servers", servers: [waiting] } as ResponseBody),
      );
      await loadMcpServers();
      render(<McpPage />);
      act(() =>
        applyMcpEvent({
          type: "mcp_sync_changed",
          status: {
            ...status,
            confirm: [
              {
                device_id: "dev_desk",
                name: "desk",
                fingerprint: "A41D 0E77 5C2B 93F0 18D6",
                ask: "accept" as const,
                key_changed: true,
              },
            ],
          },
        }),
      );
      const text = screen.getByRole("main").textContent ?? "";
      expect(text).toContain("そのコンピューターの鍵が変わりました");
      expect(text).not.toContain("このコンピューターの鍵が変わりました");
    } finally {
      await setLocalePreference("en");
    }
  });

  it("says only that it waits when no computer is known to hold it", async () => {
    setMcpRequesterForTests(() =>
      Promise.resolve({ type: "mcp_servers", servers: [waiting] } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() => applyMcpEvent({ type: "mcp_sync_changed", status }));
    const text = banner();
    expect(text).toContain("Waiting for secrets from another machine.");
    expect(text).not.toContain("desk");
    expect(text).not.toContain("studio");
  });
});

describe("a server held back from sync (ADR-136 rule 8)", () => {
  it("says why it does not reach the other computers", async () => {
    const held: McpServerView = {
      ...waiting,
      status: "ready",
      tool_count: 3,
      sync: { from_machine: null, waiting: false, held_back: true },
    };
    setMcpRequesterForTests(() =>
      Promise.resolve({ type: "mcp_servers", servers: [held] } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    expect(screen.getByRole("main").textContent ?? "").toContain(
      "This server doesn't sync to your other computers",
    );
  });

  it("names the reason when it is known", async () => {
    const cases = [
      ["missing_value", "one of its secret values is missing here"],
      ["values_too_large", "its secret values are too large to send"],
      ["definition_too_large", "its command, arguments or URL are too large to send"],
    ] as const;
    for (const [reason, says] of cases) {
      const held: McpServerView = {
        ...waiting,
        status: "ready",
        tool_count: 3,
        sync: { from_machine: null, waiting: false, held_back: true, held_reason: reason },
      };
      setMcpRequesterForTests(() =>
        Promise.resolve({ type: "mcp_servers", servers: [held] } as ResponseBody),
      );
      await loadMcpServers();
      render(<McpPage />);
      expect(screen.getByRole("main").textContent ?? "").toContain(says);
      cleanup();
      resetMcpStore();
    }
  });
});

describe("what the MCP page says and allows while syncing (ADR-136 rule 9)", () => {
  const base = {
    last_sync: null,
    message: null,
    waiting: 1,
    conflicts: [],
    fingerprint: null,
    awaiting_confirmation: false,
    waiting_on: [],
    accept_here: [],
    confirm_on: [],
    confirm: [],
  };

  it("a server waiting for its secrets has no switches to flip", async () => {
    const sent: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      sent.push(request);
      return Promise.resolve({
        type: "mcp_servers",
        servers: [
          {
            ...waiting,
            enabled: {
              by_harness: [{ harness: "codex", enabled: true }],
              by_machine: [],
            },
          },
        ],
      } as ResponseBody);
    });
    await loadMcpServers();
    render(<McpPage />);
    const switches = screen.queryAllByRole("switch");
    expect(switches.length).toBeGreaterThan(0);
    for (const toggle of switches) {
      expect(toggle).toHaveProperty("disabled", true);
      fireEvent.click(toggle);
    }
    await act(async () => undefined);
    expect(sent.some((request) => request.type === "set_enabled")).toBe(false);
  });

  it("a rein-connect without MCP sync is said to need the update, not to be offline", async () => {
    setMcpRequesterForTests(() =>
      Promise.resolve({ type: "mcp_servers", servers: [waiting] } as ResponseBody),
    );
    await loadMcpServers();
    render(<McpPage />);
    act(() =>
      applyMcpEvent({ type: "mcp_sync_changed", status: { ...base, state: "needs_update" } }),
    );
    const text = screen.getByRole("main").textContent ?? "";
    expect(text).toContain("doesn't sync MCP servers yet; it needs the update");
    expect(text).not.toContain("Can't reach rein-connect");
  });
});

describe("the MCP Apps switch on the MCP page (ADR-149)", () => {
  it("a switch another client of this computer flips shows here, and the next click flips it back (ADR-149)", async () => {
    const ready: McpServerView = {
      ...waiting,
      status: "ready",
      sync: { from_machine: "desk", waiting: false, held_back: false },
    };
    const sent: McpRequest[] = [];
    setMcpRequesterForTests((request) => {
      sent.push(request);
      if (request.type === "set_apps_enabled") {
        return Promise.resolve({
          type: "mcp_server",
          server: { ...ready, apps_enabled: request.enabled },
        } as ResponseBody);
      }
      return Promise.resolve({ type: "mcp_servers", servers: [ready] } as ResponseBody);
    });
    await loadMcpServers();
    render(<McpPage />);
    const toggle = () => screen.getByRole("switch", { name: "Show linear’s apps in threads" });
    expect(toggle().getAttribute("aria-checked")).toBe("true");

    // A phone on the same daemon turns them off.
    act(() => applyMcpEvent({ type: "mcp_apps_changed", server: "linear", enabled: false }));
    expect(toggle().getAttribute("aria-checked")).toBe("false");

    // This window's next click turns them back on, not off again.
    await act(async () => {
      fireEvent.click(toggle());
    });
    expect(sent.filter((request) => request.type === "set_apps_enabled")).toEqual([
      { type: "set_apps_enabled", name: "linear", enabled: true },
    ]);
    expect(toggle().getAttribute("aria-checked")).toBe("true");
  });
});
