// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  AgentToolSettings,
  ClientRequest,
  McpRequest,
  OutsideAgentSignIn,
  OutsideAgentView,
  ResponseBody,
} from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { renderOpen } from "@/test/computers";

const client = vi.hoisted(() => ({
  request: (_body: unknown): Promise<unknown> => Promise.reject(new Error("unexpected request")),
  onReady: () => () => undefined,
  onStatus: () => () => undefined,
}));

// One computer, in front, by default: Settings reaches it through the scope
// (ADR-159). A test may put other computers in front or beside it.
const app = vi.hoisted(() => ({
  keys: ["local"] as string[],
  machines: {} as Record<string, { name: string }>,
  /** Every computer but `local` has a client of its own. */
  others: new Map<string, unknown>(),
  /** Whether `local`'s client is this desktop's own daemon, proven (ADR-142). */
  ownProven: true,
}));

vi.mock("@/features/remote/ownDaemon", () => ({
  useOwnDaemon: () =>
    app.ownProven ? { client, transport: "loopback", status: "online", hostName: null } : null,
}));

vi.mock("@/lib/store/appStore", () => {
  const state = () => ({
    connection: { status: "online" },
    focus: app.keys[0],
    machines: app.machines,
  });
  return {
    getClient: () => client,
    onClientChange: () => () => undefined,
    pushToast: vi.fn(),
    clientFor: (key: string) => {
      if (key === "local") return client;
      if (!app.others.has(key)) app.others.set(key, { ...client });
      return app.others.get(key);
    },
    connectedMachines: () => app.keys,
    sliceFor: () => ({ connection: { status: "online" }, daemonMachineId: null }),
    getState: state,
    useApp: (selector: (value: unknown) => unknown) => selector(state()),
  };
});

import { resetScopedResourcesForTests } from "@/features/settingsScope/resource";
import { resetComputerStoresForTests } from "@/features/settingsScope/ScopedPage";
import { pushToast } from "@/lib/store/appStore";
import { AccessSettings } from "./AccessSettings";
import { resetAccessStore, setAccessRequesterForTests } from "./store";

await ensureNamespaces(["settings", "thread"]);

const agent: OutsideAgentView = {
  client_id: "rein_client_1",
  name: "Claude Code",
  level: "read_only",
  connected_at: "2026-11-22T10:00:00.000Z",
  last_used_at: "2026-11-22T11:00:00.000Z",
  expires_at: "2026-12-22T10:00:00.000Z",
};

function ok(response: ResponseBody): Promise<ResponseBody> {
  return Promise.resolve(response);
}

beforeEach(() => {
  app.keys = ["local"];
  app.machines = {};
  app.others = new Map();
  app.ownProven = true;
  resetAccessStore();
  resetComputerStoresForTests();
  resetScopedResourcesForTests();
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: vi.fn(() => Promise.resolve()) },
  });
  setAccessRequesterForTests((body) => {
    if (body.type !== "mcp") throw new Error("unexpected request");
    switch (body.request.type) {
      case "outside_agent_settings":
        return ok({ type: "outside_agent_settings", settings: { enabled: true } });
      case "list_outside_agents":
        return ok({
          type: "outside_agents",
          agents: [agent],
          mcp_url: "http://127.0.0.1:47800/mcp/outside",
        });
      case "revoke_outside_agent":
        return ok({ type: "ack" });
      case "list_outside_agent_sign_ins":
        return ok({ type: "outside_agent_sign_ins", sign_ins: [] });
      case "agent_tools":
        return ok({
          type: "agent_tools",
          settings: { enabled: { by_harness: [], by_machine: [] } },
        });
      default:
        throw new Error(`unexpected MCP request ${body.request.type}`);
    }
  });
});

afterEach(() => {
  cleanup();
  resetAccessStore();
  setAccessRequesterForTests(null);
  window.localStorage.clear();
});

describe("the Sharing & access page", () => {
  it("names a connected agent and its level", async () => {
    render(<AccessSettings />);
    expect(await screen.findByRole("button", { name: "Revoke Claude Code" })).toBeTruthy();
    expect(document.body.textContent).toContain("Read only");
    expect(document.body.textContent).toContain("nothing changes");
  });

  it("copies the outside-agent URL", async () => {
    render(<AccessSettings />);
    await screen.findByRole("button", { name: "Revoke Claude Code" });
    fireEvent.click(screen.getByRole("button", { name: "Copy the outside-agent MCP URL" }));
    await waitFor(() =>
      expect(navigator.clipboard.writeText).toHaveBeenCalledWith(
        "http://127.0.0.1:47800/mcp/outside",
      ),
    );
    expect(
      screen.getByRole("button", { name: "Copy the outside-agent MCP URL" }).textContent,
    ).toContain("Copied");
  });

  it("asks for a loopback listener when the daemon advertises no URL", async () => {
    setAccessRequesterForTests((body) => {
      if (body.type !== "mcp") throw new Error("unexpected request");
      switch (body.request.type) {
        case "outside_agent_settings":
          return ok({ type: "outside_agent_settings", settings: { enabled: true } });
        case "list_outside_agents":
          return ok({ type: "outside_agents", agents: [], mcp_url: "" });
        case "list_outside_agent_sign_ins":
          return ok({ type: "outside_agent_sign_ins", sign_ins: [] });
        default:
          return ok({
            type: "agent_tools",
            settings: { enabled: { by_harness: [], by_machine: [] } },
          });
      }
    });
    render(<AccessSettings />);
    expect(await screen.findByText("Outside agents need a loopback listener")).toBeTruthy();
    expect(document.body.textContent).not.toContain("Waiting for the daemon");
    const copy = screen.getByRole("button", {
      name: "Copy the outside-agent MCP URL",
    }) as HTMLButtonElement;
    expect(copy.disabled).toBe(true);
  });

  it("revokes an agent after confirmation", async () => {
    render(<AccessSettings />);
    await screen.findByRole("button", { name: "Revoke Claude Code" });
    fireEvent.click(screen.getByRole("button", { name: "Revoke Claude Code" }));
    const confirm = screen.getAllByRole("button", { name: "Revoke" }).at(-1);
    expect(confirm).toBeTruthy();
    fireEvent.click(confirm as HTMLElement);
    await waitFor(() =>
      expect(document.body.textContent).toContain("No outside agent is connected"),
    );
  });
});

describe("when outside agents are off in Labs", () => {
  it("hides the sign-in section and says where the feature lives", async () => {
    setAccessRequesterForTests((body) => {
      if (body.type !== "mcp") throw new Error("unexpected request");
      switch (body.request.type) {
        case "outside_agent_settings":
          return ok({ type: "outside_agent_settings", settings: { enabled: false } });
        case "list_outside_agents":
          return ok({ type: "outside_agents", agents: [], mcp_url: "http://127.0.0.1:1/mcp" });
        case "list_outside_agent_sign_ins":
          return ok({ type: "outside_agent_sign_ins", sign_ins: [pendingSignIn] });
        default:
          return ok({
            type: "agent_tools",
            settings: { enabled: { by_harness: [], by_machine: [] } },
          });
      }
    });
    render(<AccessSettings />);
    expect(await screen.findByText(/Outside agents are in Labs/)).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Outside agents" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Copy the outside-agent MCP URL" })).toBeNull();
    expect(screen.queryByText("Codex wants to connect")).toBeNull();
  });
});

const pendingSignIn: OutsideAgentSignIn = {
  request_id: "rein_auth_1",
  client_name: "Codex",
  redirect_uri: "http://localhost:1455/cb",
  redirect_origin: "http://localhost:1455",
  requested_at: "2026-11-22T10:00:00.000Z",
  expires_at: "2026-11-22T10:10:00.000Z",
};

describe("a sign-in waiting for the person", () => {
  function withSignIn() {
    setAccessRequesterForTests((body) => {
      if (body.type !== "mcp") throw new Error("unexpected request");
      switch (body.request.type) {
        case "outside_agent_settings":
          return ok({ type: "outside_agent_settings", settings: { enabled: true } });
        case "list_outside_agents":
          return ok({ type: "outside_agents", agents: [], mcp_url: "http://127.0.0.1:1/mcp" });
        case "list_outside_agent_sign_ins":
          return ok({ type: "outside_agent_sign_ins", sign_ins: [pendingSignIn] });
        case "respond_outside_agent_sign_in":
          return ok({ type: "ack" });
        default:
          return ok({
            type: "agent_tools",
            settings: { enabled: { by_harness: [], by_machine: [] } },
          });
      }
    });
  }

  it("shows the callback, calls the name unverified and needs a level", async () => {
    withSignIn();
    render(<AccessSettings />);
    expect(await screen.findByText("Codex wants to connect")).toBeTruthy();
    expect(document.body.textContent).toContain("Unverified name");
    expect(document.body.textContent).toContain("http://localhost:1455");
    const approve = screen.getByRole("button", { name: "Approve" }) as HTMLButtonElement;
    expect(approve.disabled).toBe(true);
    fireEvent.click(screen.getByRole("radio", { name: /Supervised/ }));
    await waitFor(() => expect(approve.disabled).toBe(false));
  });

  it("answers the sign-in with the chosen level", async () => {
    const answered: unknown[] = [];
    setAccessRequesterForTests((body) => {
      if (body.type !== "mcp") throw new Error("unexpected request");
      switch (body.request.type) {
        case "outside_agent_settings":
          return ok({ type: "outside_agent_settings", settings: { enabled: true } });
        case "list_outside_agents":
          return ok({ type: "outside_agents", agents: [], mcp_url: "http://127.0.0.1:1/mcp" });
        case "list_outside_agent_sign_ins":
          return ok({ type: "outside_agent_sign_ins", sign_ins: [pendingSignIn] });
        case "respond_outside_agent_sign_in":
          answered.push(body.request);
          return ok({ type: "ack" });
        default:
          return ok({
            type: "agent_tools",
            settings: { enabled: { by_harness: [], by_machine: [] } },
          });
      }
    });
    render(<AccessSettings />);
    await screen.findByText("Codex wants to connect");
    fireEvent.click(screen.getByRole("radio", { name: /Read only/ }));
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await waitFor(() =>
      expect(answered).toEqual([
        {
          type: "respond_outside_agent_sign_in",
          request_id: "rein_auth_1",
          decision: "approve",
          level: "read_only",
        },
      ]),
    );
    await waitFor(() => expect(screen.queryByText("Codex wants to connect")).toBeNull());
  });
});

describe("the MCP URL when this app is a remote client", () => {
  it("does not hand out a loopback URL as if it worked from here", async () => {
    app.keys = ["machine:host_1"];
    app.machines = { "machine:host_1": { name: "Studio" } };
    render(<AccessSettings />);
    await waitFor(() => expect(document.body.textContent).toContain("Studio"));
    expect(screen.queryByRole("button", { name: "Copy the outside-agent MCP URL" })).toBeNull();
    expect(document.body.textContent).toContain("cannot reach it yet");
  });

  it("decides for each computer: this device's own URL copies, another's is named", async () => {
    app.keys = ["local", "machine:host_1"];
    app.machines = { local: { name: "Desk" }, "machine:host_1": { name: "Studio" } };
    renderOpen(<AccessSettings />);
    await waitFor(() => expect(document.body.textContent).toContain("cannot reach it yet"));
    // One copy button, for this device's own computer only.
    await waitFor(() =>
      expect(
        screen.getAllByRole("button", { name: "Copy the outside-agent MCP URL" }),
      ).toHaveLength(1),
    );
    const notes = [...document.querySelectorAll("p")].filter((p) =>
      p.textContent?.includes("cannot reach it yet"),
    );
    expect(notes).toHaveLength(1);
    expect(notes[0]?.textContent).toContain("Studio");
    expect(notes[0]?.textContent).not.toContain("Desk");
  });

  it("treats a direct pairing in front as another computer: its loopback URL is not offered", async () => {
    // `local` is this device's way in, here a pairing with a computer on the
    // LAN, not the daemon this desktop runs.
    app.ownProven = false;
    app.machines = { local: { name: "Lanbox" } };
    render(<AccessSettings />);
    await waitFor(() => expect(document.body.textContent).toContain("cannot reach it yet"));
    expect(document.body.textContent).toContain("Lanbox");
    expect(screen.queryByRole("button", { name: "Copy the outside-agent MCP URL" })).toBeNull();
  });
});

describe("rein's tools when no computer answers", () => {
  it("says why and offers another read instead of a skeleton that never ends", async () => {
    // The fake client refuses every request it was not told about, agent_tools included.
    render(<AccessSettings />);
    const group = (
      await screen.findByRole("heading", { name: "rein tools in your agents" })
    ).closest(".q-group") as HTMLElement;
    await waitFor(() => expect(group.textContent).toContain("unexpected request"));
    expect(group.querySelector("[aria-busy='true'], [data-slot='skeleton']")).toBeNull();
    expect(screen.getAllByRole("button", { name: "Try again" }).length).toBeGreaterThan(0);
  });
});

describe("the outside agents of a computer that cannot say", () => {
  it("says why and offers another read, never a placeholder that stays", async () => {
    setAccessRequesterForTests((body) =>
      body.type === "mcp" && body.request.type === "outside_agent_settings"
        ? Promise.reject(new Error("This rein does not know that request."))
        : ok({ type: "ack" }),
    );
    render(<AccessSettings />);
    const group = (await screen.findByRole("heading", { name: "Outside agents" })).closest(
      ".q-group",
    ) as HTMLElement;
    expect(group.textContent).toContain("This rein does not know that request.");
    expect(group.querySelector("button")?.textContent).toBe("Try again");
    await waitFor(() => expect(document.querySelector("[aria-busy='true']")).toBeNull());
  });
});

describe("what agents may also do", () => {
  const FORGE = "Act on pull requests and CI";
  const THREADS = "Work with other threads";
  const refuseAll = client.request;

  /** A daemon that keeps the tool settings; `answer` may replace its reply to a write. */
  function daemon(
    initial: Partial<AgentToolSettings>,
    answer?: (request: McpRequest, store: () => ResponseBody) => Promise<ResponseBody>,
  ) {
    let settings: AgentToolSettings = { enabled: { by_harness: [], by_machine: [] }, ...initial };
    const writes: McpRequest[] = [];
    const reply = (): ResponseBody => ({ type: "agent_tools", settings });
    return {
      writes,
      settings: () => settings,
      request: (raw: unknown): Promise<unknown> => {
        const body = raw as ClientRequest;
        if (body.type !== "mcp") return Promise.reject(new Error("unexpected request"));
        const request = body.request;
        if (request.type === "agent_tools") return ok(reply());
        const store = () => {
          if (request.type === "set_agent_capability") {
            settings = { ...settings, [request.capability]: request.enabled };
          } else if (request.type === "set_agent_tools_enabled") {
            const { harness, enabled } = request;
            settings = {
              ...settings,
              enabled: { by_harness: [{ harness, enabled }], by_machine: [] },
            };
          }
          return reply();
        };
        writes.push(request);
        return answer ? answer(request, store) : ok(store());
      },
    };
  }

  const toggle = (name: string) => screen.findByRole("switch", { name });
  const isOn = (element: HTMLElement) => element.getAttribute("aria-checked") === "true";

  beforeEach(() => vi.mocked(pushToast).mockClear());
  afterEach(() => {
    client.request = refuseAll;
  });

  it("starts off and says what each one allows and where", async () => {
    client.request = daemon({ forge_actions: false, thread_coordination: false }).request;
    render(<AccessSettings />);
    expect(isOn(await toggle(FORGE))).toBe(false);
    expect(isOn(await toggle(THREADS))).toBe(false);
    expect(document.body.textContent).toContain("reviewing and merging without asking you");
    expect(document.body.textContent).toContain("read, start, message and change");
    expect(document.body.textContent).toContain("Only full-access turns");
    expect(document.body.textContent).toContain("outside agents");
  });

  it("turns on one alone and leaves the other and the harness switches as they are", async () => {
    const own = daemon({
      enabled: { by_harness: [{ harness: "codex", enabled: false }], by_machine: [] },
      forge_actions: false,
      thread_coordination: false,
    });
    client.request = own.request;
    render(<AccessSettings />);
    fireEvent.click(await toggle(FORGE));
    await waitFor(async () => expect(isOn(await toggle(FORGE))).toBe(true));
    await waitFor(() => expect(own.settings().forge_actions).toBe(true));
    expect(own.writes).toEqual([
      { type: "set_agent_capability", capability: "forge_actions", enabled: true },
    ]);
    expect(isOn(await toggle(THREADS))).toBe(false);
    expect(isOn(await toggle("rein tools in Codex"))).toBe(false);

    const threads = await toggle(THREADS);
    await waitFor(() => expect(threads.hasAttribute("disabled")).toBe(false));
    fireEvent.click(threads);
    await waitFor(() =>
      expect(own.writes.at(-1)).toEqual({
        type: "set_agent_capability",
        capability: "thread_coordination",
        enabled: true,
      }),
    );
  });

  it("keeps both when a harness switch changes", async () => {
    const own = daemon({ forge_actions: true, thread_coordination: false });
    client.request = own.request;
    render(<AccessSettings />);
    fireEvent.click(await toggle("rein tools in Codex"));
    await waitFor(() =>
      expect(own.writes).toEqual([
        { type: "set_agent_tools_enabled", harness: "codex", enabled: false },
      ]),
    );
    expect(isOn(await toggle(FORGE))).toBe(true);
    expect(isOn(await toggle(THREADS))).toBe(false);
  });

  it("goes back and says so when the computer refuses", async () => {
    client.request = daemon({ forge_actions: false, thread_coordination: false }, () =>
      Promise.reject(new Error("could not save the rein tool switch")),
    ).request;
    render(<AccessSettings />);
    fireEvent.click(await toggle(FORGE));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ variant: "error" })),
    );
    expect(isOn(await toggle(FORGE))).toBe(false);
  });

  it("does not show a change the reply says was not stored", async () => {
    // Answers with its settings as they are, without storing anything.
    const own = daemon({ forge_actions: true, thread_coordination: false }, () =>
      ok({ type: "agent_tools", settings: own.settings() }),
    );
    client.request = own.request;
    render(<AccessSettings />);
    fireEvent.click(await toggle(FORGE));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ variant: "error" })),
    );
    expect(isOn(await toggle(FORGE))).toBe(true);
  });

  it("shows what the computer stores when the answer to a change was lost", async () => {
    client.request = daemon(
      { forge_actions: false, thread_coordination: false },
      (_request, store) => {
        store();
        return Promise.reject(new Error("the connection dropped"));
      },
    ).request;
    render(<AccessSettings />);
    fireEvent.click(await toggle(FORGE));
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    // The grant did land: showing it as off would hide what agents may do.
    await waitFor(async () => expect(isOn(await toggle(FORGE))).toBe(true));
  });

  it("offers no switch on a computer that predates them", async () => {
    const old = daemon({});
    client.request = old.request;
    app.machines = { local: { name: "Desk" } };
    render(<AccessSettings />);
    expect(isOn(await toggle("rein tools in Codex"))).toBe(true);
    expect(screen.getByText(FORGE)).toBeTruthy();
    expect(screen.queryByRole("switch", { name: FORGE })).toBeNull();
    expect(screen.queryByRole("switch", { name: THREADS })).toBeNull();
    expect(document.body.textContent).toContain("Desk needs an update");
    expect(old.writes).toEqual([]);
  });

  it("writes to the computers that have it and names the one that does not", async () => {
    const own = daemon({ forge_actions: false, thread_coordination: false });
    const old = daemon({});
    client.request = own.request;
    app.keys = ["local", "machine:host_1"];
    app.machines = { local: { name: "Desk" }, "machine:host_1": { name: "Studio" } };
    app.others.set("machine:host_1", { ...client, request: old.request });
    render(<AccessSettings />);
    await waitFor(() => expect(document.body.textContent).toContain("Studio needs an update"));
    fireEvent.click(await toggle(THREADS));
    await waitFor(() => expect(own.settings().thread_coordination).toBe(true));
    expect(old.writes).toEqual([]);
  });
});
