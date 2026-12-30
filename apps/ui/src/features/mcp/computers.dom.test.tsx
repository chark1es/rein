// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, McpRequest, McpServerView, ResponseBody } from "@/gen";

/**
 * Two computers with the same synced server, which has the same id on both.
 * The computer in front changes while a request to the other one runs.
 */
type Computer = {
  /** The number of the one that answers there. */
  computer: number;
  prActions: boolean;
  mcpEdits: boolean;
  asked: McpRequest[];
  answer: (request: McpRequest) => ResponseBody | Promise<ResponseBody> | undefined;
  request: (body: ClientRequest) => Promise<ResponseBody>;
  onEvent: () => () => void;
  onReady: (listener: () => void) => () => void;
  ready: Set<() => void>;
};

const world = vi.hoisted(() => ({
  front: "a" as "a" | "b",
  state: {} as Record<string, unknown>,
  storeListeners: new Set<() => void>(),
  clientListeners: new Set<(client: unknown) => void>(),
  computers: {} as Record<"a" | "b", unknown>,
}));

vi.mock("@/lib/store/appStore", async () => {
  const { useSyncExternalStore } = await import("react");
  return {
    getClient: () => world.computers[world.front],
    getState: () => world.state,
    onClientChange: (listener: (client: unknown) => void) => {
      world.clientListeners.add(listener);
      return () => world.clientListeners.delete(listener);
    },
    pushToast: vi.fn(),
    setLibrarySelected: vi.fn(),
    useApp: (selector: (state: unknown) => unknown) =>
      useSyncExternalStore(
        (listener) => {
          world.storeListeners.add(listener);
          return () => world.storeListeners.delete(listener);
        },
        () => selector(world.state),
      ),
  };
});

import { ensureNamespaces } from "@/lib/i18n";
import { pushToast } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { McpImportDialog, McpServerDialog } from "./McpDialogs";
import { McpPage } from "./McpPage";
import {
  createMcpServer,
  ensureMcpEvents,
  finishMcpSignIn,
  getMcpState,
  loadMcpServers,
  removeMcpServer,
  resetMcpStore,
  setMcpEnabled,
  signOutMcpServer,
  stopMcpEvents,
  updateMcpServer,
} from "./store";

await ensureNamespaces(["dialogs", "library", "settings"]);

function linear(patch: Partial<McpServerView> = {}): McpServerView {
  return {
    id: "srv-1",
    name: "linear",
    status: "error",
    tool_count: 0,
    tags: [],
    last_error: null,
    transport: { type: "http", url: "https://mcp.linear.test/mcp", header_keys: [] },
    enabled: { by_machine: [], by_harness: [] },
    runs_on: null,
    shared_to: [],
    imported_from: null,
    updated_at: "2026-12-11T10:00:00.000Z",
    apps_enabled: true,
    sign_in: "needed",
    ...patch,
  };
}

function computer(server: McpServerView): Computer {
  const self: Computer = {
    computer: 1,
    prActions: true,
    mcpEdits: true,
    asked: [],
    answer: () => undefined,
    ready: new Set(),
    request: async (body) => {
      if (body.type !== "mcp") throw new Error(body.type);
      self.asked.push(body.request);
      return (
        (await self.answer(body.request)) ??
        (body.request.type === "pending_approvals"
          ? ({ type: "mcp_approvals", approvals: [] } as ResponseBody)
          : { type: "mcp_servers", servers: [server] })
      );
    },
    onEvent: () => () => undefined,
    onReady: (listener) => {
      self.ready.add(listener);
      return () => self.ready.delete(listener);
    },
  };
  return self;
}

let a: Computer;
let b: Computer;

const stateFor = (key: "a" | "b") => ({
  focus: key,
  localHostId: `host_${key}`,
  hosts: { host_a: { name: "atlas" }, host_b: { name: "borealis" } },
  connection: { status: "online" },
  ui: { layout: { librarySelected: "linear" } },
});

/** The hosts menu brings another connected computer to the front. */
const bringForward = (key: "a" | "b") =>
  act(async () => {
    world.front = key;
    world.state = stateFor(key);
    for (const listener of [...world.clientListeners]) listener(world.computers[key]);
    for (const listener of [...world.storeListeners]) listener();
    for (const listener of [...(world.computers[key] as Computer).ready]) listener();
  });

/** Another computer answers at the address of the one in front. */
const takePlace = () =>
  act(async () => {
    a.computer = 2;
    for (const listener of [...world.storeListeners]) listener();
    for (const listener of [...a.ready]) listener();
  });

/** An answer that comes when it is let go. */
function late(body: ResponseBody) {
  let release: () => void = () => undefined;
  const answer = new Promise<ResponseBody>((resolve) => {
    release = () => resolve(body);
  });
  return { answer, release: () => act(async () => release()) };
}

beforeAll(installPopupStubs);
beforeEach(async () => {
  vi.mocked(pushToast).mockClear();
  a = computer(linear());
  b = computer(linear());
  Object.assign(world, { front: "a", state: stateFor("a"), computers: { a, b } });
  resetMcpStore();
  ensureMcpEvents();
  await loadMcpServers();
});
afterEach(() => {
  cleanup();
  stopMcpEvents();
});

describe("another computer comes to the front (ADR-265)", () => {
  it("shows no sign-in of the computer before it", async () => {
    a.answer = (request) =>
      request.type === "sign_in"
        ? {
            type: "mcp_sign_in",
            sign_in: {
              server: "linear",
              authorization_url: "https://auth.linear.test/authorize?state=a",
              host: "auth.linear.test",
              redirect_uri: "http://127.0.0.1:41873/callback",
              expires_at: new Date(Date.now() + 600_000).toISOString(),
            },
          }
        : undefined;
    render(<McpPage />);
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Sign in" })));
    expect(screen.getByText(/A browser on atlas finishes by itself/)).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Address of the last page"), {
      target: { value: "127.0.0.1:41873/callback?code=c&state=a" },
    });

    await bringForward("b");
    expect(screen.queryByRole("button", { name: "Open sign-in page" })).toBeNull();
    expect(screen.queryByLabelText("Address of the last page")).toBeNull();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeTruthy();
    expect(b.asked.some((request) => request.type === "finish_sign_in")).toBe(false);
  });

  it("closes a dialog about the other computer's server", async () => {
    render(<McpPage />);
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Remove" })));
    expect(await screen.findByRole("dialog")).toBeTruthy();
    await bringForward("b");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(b.asked.some((request) => request.type === "remove")).toBe(false);
  });

  it.each([
    ["a finished sign-in", () => finishMcpSignIn("linear", "127.0.0.1/callback")],
    ["a sign-out", () => signOutMcpServer("linear")],
    ["a switch", () => setMcpEnabled("linear", { harness: "codex" }, false)],
    ["a new server", () => createMcpServer({ name: "linear" } as never)],
  ])("keeps the late answer to %s out of the list in front", async (_what, press) => {
    const { answer, release } = late({
      type: "mcp_server",
      server: linear({ status: "ready", sign_in: "signed_in", tool_count: 9 }),
    });
    a.answer = (request) =>
      ["finish_sign_in", "sign_out", "set_enabled", "create"].includes(request.type)
        ? answer
        : undefined;
    const pressed = press();
    await bringForward("b");
    expect(getMcpState().pending).toEqual({});
    await release();
    await pressed;
    expect(getMcpState().servers).toEqual([linear()]);
    expect(getMcpState().pending).toEqual({});
  });

  it("puts nothing back into the list in front when a removal is refused late", async () => {
    let refuse: () => void = () => undefined;
    a.answer = (request) =>
      request.type === "remove"
        ? new Promise((_, reject) => {
            refuse = () => reject(new Error("in use"));
          })
        : undefined;
    const removed = removeMcpServer("linear");
    b = computer(linear({ name: "other", id: "srv-2" }));
    world.computers.b = b;
    await bringForward("b");
    await act(async () => refuse());
    expect(await removed).toBe(false);
    expect(getMcpState().servers.map((server) => server.name)).toEqual(["other"]);
  });

  it("sends every step of a save to the computer it was started on", async () => {
    // An older daemon is asked for its list first, then for the change.
    a.mcpEdits = false;
    const { answer, release } = late({ type: "mcp_servers", servers: [] });
    a.answer = (request) => {
      if (request.type === "list_servers") return answer;
      return request.type === "upsert" ? { type: "mcp_server", server: linear() } : undefined;
    };
    const saved = createMcpServer({ name: "sentry" } as never);
    await bringForward("b");
    await release();
    expect(await saved).toMatchObject({ ok: true });
    expect(a.asked.some((request) => request.type === "upsert")).toBe(true);
    expect(b.asked.some((request) => request.type === "upsert")).toBe(false);
  });

  it("ends an import of several servers with its dialog, and takes no step of it there", async () => {
    // An older daemon is asked for one server at a time.
    const { answer, release } = late({ type: "mcp_server", server: linear({ name: "one" }) });
    const { transport } = linear();
    const candidates = ["one", "two"].map((name) => ({
      name,
      transport,
      origin: "~/.claude.json",
      existing: false,
    }));
    a.answer = (request) => {
      if (request.type === "resolve_conflict") return answer;
      if (request.type !== "import") return undefined;
      const { harness } = request;
      const found = harness === "claude_code" ? candidates : [];
      const preview = { harness, origins: [], candidates: found, conflicts: [], selective: false };
      return { type: "mcp_import_preview", preview };
    };
    const dialog = render(<McpImportDialog open onClose={() => undefined} />);
    fireEvent.click(await screen.findByRole("button", { name: "Import 2 servers" }));
    const steps = (of: Computer) => of.asked.filter(({ type }) => type === "resolve_conflict");
    await waitFor(() => expect(steps(a)).toHaveLength(1));
    // Choosing another computer mounts the page anew.
    await bringForward("b");
    dialog.unmount();
    await release();
    expect(steps(a)).toHaveLength(1);
    expect(b.asked.map(({ type }) => type)).not.toContain("resolve_conflict");
    expect(getMcpState().servers).toEqual([linear()]);
  });

  it("reads the list in front though the other one was still on its way", async () => {
    b = computer(linear({ name: "other", id: "srv-2" }));
    world.computers.b = b;
    const { answer, release } = late({ type: "mcp_servers", servers: [linear()] });
    a.answer = (request) => (request.type === "list_servers" ? answer : undefined);
    const first = loadMcpServers({ force: true });
    await bringForward("b");
    await release();
    await first;
    expect(getMcpState().servers.map((server) => server.name)).toEqual(["other"]);
    expect(getMcpState().loading).toBe(false);
  });
});

describe("another computer answers at the same address", () => {
  it("closes a question about a server of the one before it, and says so", async () => {
    render(<McpPage />);
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Remove" })));
    expect(await screen.findByRole("dialog")).toBeTruthy();
    // It has a server of the same id.
    await takePlace();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(vi.mocked(pushToast).mock.calls.map(([toast]) => toast.title)).toEqual([
      "This is another computer now",
    ]);
    expect(a.asked.some((request) => request.type === "remove")).toBe(false);
  });

  it("keeps what was typed for a new server, and sends it nowhere", async () => {
    render(<McpServerDialog open server={null} onClose={() => undefined} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "sentry" } });
    await takePlace();
    expect(screen.getByRole("alert").textContent).toContain("This is another computer now.");
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("sentry");
    const add = screen.getByRole("button", { name: "Add server" }) as HTMLButtonElement;
    expect(add.disabled).toBe(true);
  });

  it("sends the second step of a save to neither", async () => {
    a.mcpEdits = false;
    const { answer, release } = late({ type: "mcp_servers", servers: [] });
    a.answer = (request) => (request.type === "list_servers" ? answer : undefined);
    const saved = createMcpServer({ name: "sentry" } as never);
    a.computer = 2;
    await release();
    expect(await saved).toMatchObject({ ok: false });
    expect(a.asked.some((request) => request.type === "upsert")).toBe(false);
  });
});

it("saves nothing to an older daemon over a list that could not be read", async () => {
  // It replaces by name, and somebody may have added one of that name since.
  a.mcpEdits = false;
  a.answer = (request) => {
    if (request.type === "list_servers") throw new Error("busy");
    return undefined;
  };
  expect(await createMcpServer({ name: "sentry" } as never)).toMatchObject({ ok: false });
  expect(await updateMcpServer(linear(), {})).toMatchObject({ ok: false });
  expect(a.asked.some((request) => request.type === "upsert")).toBe(false);
});
