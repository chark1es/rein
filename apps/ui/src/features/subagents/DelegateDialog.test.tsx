// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import "@/lib/i18n";
import type { ThreadSummary } from "@/gen";

const mock = vi.hoisted(() => {
  const state: Record<string, unknown> & { hosts: Record<string, unknown> } = {
    hosts: {},
  };
  const subagents = {
    delegateOpen: true,
    spawning: false,
    error: null as string | null,
  };
  /** Whether the daemons read a delegation's launch choices. */
  const launch = { supported: false };
  const projects: { byMachine: Record<string, unknown> } = { byMachine: {} };
  const request = vi.fn();
  // One client per computer, as the app keeps it: a store belongs to its client.
  const clients = new Map<string, { request: typeof request; subagentLaunch: boolean }>();
  return {
    state,
    subagents,
    projects,
    launch,
    closeDelegate: vi.fn(),
    spawnSubagent: vi.fn(),
    request,
    clients,
  };
});

vi.mock("@/features/projects/store", () => ({
  useProjects: (selector: (state: unknown) => unknown) => selector(mock.projects),
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: (key: string) => {
    if (!mock.clients.has(key)) {
      mock.clients.set(key, {
        request: mock.request,
        get subagentLaunch() {
          return mock.launch.supported;
        },
      });
    }
    return mock.clients.get(key);
  },
  onClientChange: () => () => undefined,
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
}));

vi.mock("./subagentStore", () => ({
  useSubagentStore: (selector: (state: unknown) => unknown) => selector(mock.subagents),
  closeDelegate: mock.closeDelegate,
}));

vi.mock("./subagentActions", () => ({
  spawnSubagent: mock.spawnSubagent,
}));

import { type HarnessState, resetHarnessStoreForTests } from "@/features/harnesses/harnessStore";
import { DelegateDialog } from "./DelegateDialog";

await ensureNamespaces(["dialogs", "thread"]);

const emptyUsage: ThreadSummary["usage"] = {
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  cost_micros: 0,
  duration_ms: 0,
  generation_ms: 0,
  tps: 0,
};

function thread(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: "th_parent",
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    agent_id: null,
    title: "Parent thread",
    workspace_path: "/home/you/api",
    branch: null,
    model: "claude-sonnet-5",
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00.000Z",
    agent_state: "idle",
    usage: emptyUsage,
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    unread: false,
    runtime_mode: "full_access",
    ...overrides,
  } as ThreadSummary;
}

describe("DelegateDialog draft", () => {
  beforeEach(() => {
    cleanup();
    for (const key of Object.keys(mock.state)) delete mock.state[key];
    mock.state.threads = {};
    mock.state.hosts = {
      host_a: { host_id: "host_a", name: "atlas", online: true, harnesses: ["claude_code"] },
    };
    mock.spawnSubagent.mockReset();
    mock.projects.byMachine = {};
    mock.subagents.delegateOpen = true;
    mock.subagents.spawning = false;
    mock.launch.supported = false;
    resetHarnessStoreForTests();
    mock.subagents.error = null;
    mock.closeDelegate.mockReset();
  });

  afterEach(() => {
    cleanup();
  });

  it("does not offer a host switched off in Connect", async () => {
    mock.state.hosts = {
      host_a: { host_id: "host_a", name: "atlas", online: true, harnesses: ["claude_code"] },
      host_b: {
        host_id: "host_b",
        name: "Ubuntu",
        online: true,
        harnesses: ["claude_code"],
        enabled: false,
      },
    };
    render(<DelegateDialog thread={thread()} />);
    const picker = await waitFor(() => screen.getByRole("combobox", { name: /Host/ }));
    fireEvent.pointerDown(picker, { button: 0, ctrlKey: false, pointerType: "mouse" });
    await screen.findByRole("option", { name: /atlas/ });
    expect(screen.queryByRole("option", { name: /Ubuntu/ })).toBeNull();
  });

  it("offers another computer of the account and sends the child there", async () => {
    Object.assign(mock.state, {
      focus: "local",
      daemonMachineId: "m_atlas",
      machines: { "machine:m_studio": { name: "Studio" } },
      elsewhere: {
        "machine:m_studio": {
          localHostId: "host_studio",
          daemonMachineId: "m_studio",
          connection: { status: "online" },
          daemonHosts: [],
          hosts: {
            host_studio: {
              host_id: "host_studio",
              name: "studio",
              online: true,
              harnesses: ["claude_code", "codex"],
            },
          },
        },
        "machine:m_nas": {
          localHostId: "host_nas",
          daemonMachineId: "m_nas",
          connection: { status: "online" },
          daemonHosts: [],
          hosts: {
            host_nas: { host_id: "host_nas", name: "NAS", online: true, harnesses: ["opencode"] },
          },
        },
      },
    });
    // The all-machines sidebar's project list for Studio (ADR-134).
    mock.projects.byMachine = {
      "machine:m_studio": {
        loaded: true,
        failed: false,
        host: "host_studio",
        home: null,
        projects: [
          { id: "prj_api", host: "host_studio", path: "/home/you/api", name: "api", git: true },
          { id: "prj_web", host: "host_studio", path: "/home/you/web", name: "web", git: true },
          { id: "prj_other", host: "host_other", path: "/srv/x", name: "elsewhere", git: false },
        ],
      },
    };
    mock.spawnSubagent.mockResolvedValue(true);
    render(<DelegateDialog thread={thread()} />);
    fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Run the benchmarks" } });
    const picker = await waitFor(() => screen.getByRole("combobox", { name: /Host/ }));
    fireEvent.pointerDown(picker, { button: 0, ctrlKey: false, pointerType: "mouse" });
    // NAS has no Claude: it is still offered; the harness follows the computer.
    const nas = await screen.findByRole("option", { name: /NAS/ });
    expect(nas.getAttribute("aria-disabled") ?? nas.getAttribute("data-disabled")).toBeNull();
    fireEvent.click(await screen.findByRole("option", { name: /Studio/ }));
    // A picker of Studio's projects on its host, its checkout and a new folder.
    const folder = await screen.findByRole("combobox", { name: /Project on Studio/ });
    fireEvent.pointerDown(folder, { button: 0, ctrlKey: false, pointerType: "mouse" });
    expect(
      await screen.findByRole("option", { name: /Its checkout of this repository/ }),
    ).toBeTruthy();
    expect(screen.getByRole("option", { name: /New folder there/ })).toBeTruthy();
    expect(screen.queryByRole("option", { name: /elsewhere/ })).toBeNull();
    fireEvent.click(screen.getByRole("option", { name: /^api/ }));
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
    await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
    expect(mock.spawnSubagent.mock.calls[0]?.[0]).toMatchObject({
      host: "host_studio",
      workspace: "prj_api",
      harness: "claude_code",
    });
  });

  it("picks the computer first, then its own harnesses and models", async () => {
    Object.assign(mock.state, {
      focus: "local",
      daemonMachineId: "m_atlas",
      machines: { "machine:m_nas": { name: "NAS" } },
      elsewhere: {
        "machine:m_nas": {
          localHostId: "host_nas",
          daemonMachineId: "m_nas",
          connection: { status: "online" },
          daemonHosts: [],
          hosts: {
            host_nas: { host_id: "host_nas", name: "NAS", online: true, harnesses: ["codex"] },
          },
        },
      },
    });
    // NAS's own Codex list, read from NAS.
    mock.request.mockResolvedValue({
      type: "harness_models",
      catalogs: [
        {
          harness: "codex",
          models: [{ id: "gpt-nas-only", label: "NAS only", default: true }],
        },
      ],
    });
    mock.projects.byMachine = {
      "machine:m_nas": {
        loaded: true,
        failed: false,
        host: "host_nas",
        home: null,
        projects: [],
      },
    };
    mock.spawnSubagent.mockResolvedValue(true);
    render(<DelegateDialog thread={thread()} />);
    fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Port it" } });
    const picker = await waitFor(() => screen.getByRole("combobox", { name: /Host/ }));
    fireEvent.pointerDown(picker, { button: 0, ctrlKey: false, pointerType: "mouse" });
    fireEvent.click(await screen.findByRole("option", { name: /NAS/ }));
    await waitFor(() =>
      expect(mock.request).toHaveBeenCalledWith(
        expect.objectContaining({ type: "list_harness_models", harness: "codex" }),
      ),
    );
    const harness = screen.getByRole("combobox", { name: /Harness/ });
    expect(harness.textContent).toContain("Codex");
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
    await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
    expect(mock.spawnSubagent.mock.calls[0]?.[0]).toMatchObject({
      host: "host_nas",
      harness: "codex",
    });
  });

  describe("the model on another computer with the same harness", () => {
    /**
     * A Codex parent on atlas, and NAS, another Codex computer offering
     * `models`, listed by its harness or by a CLIProxyAPI profile.
     */
    async function delegateToNas(
      models: { id: string; is_default?: boolean }[],
      source: { kind: "harness" } | { kind: "proxy"; profile_id: string } = { kind: "harness" },
    ) {
      mock.state.hosts = {
        host_a: { host_id: "host_a", name: "atlas", online: true, harnesses: ["codex"] },
      };
      Object.assign(mock.state, {
        focus: "local",
        daemonMachineId: "m_atlas",
        machines: { "machine:m_nas": { name: "NAS" } },
        elsewhere: {
          "machine:m_nas": {
            localHostId: "host_nas",
            daemonMachineId: "m_nas",
            connection: { status: "online" },
            daemonHosts: [],
            hosts: {
              host_nas: { host_id: "host_nas", name: "NAS", online: true, harnesses: ["codex"] },
            },
          },
        },
      });
      mock.projects.byMachine = {
        "machine:m_nas": {
          loaded: true,
          failed: false,
          host: "host_nas",
          home: null,
          projects: [],
        },
      };
      mock.request.mockResolvedValue({
        type: "harness_models",
        catalogs: [
          {
            harness: "codex",
            source,
            models: models.map((entry) => ({
              display_name: null,
              description: null,
              efforts: [],
              is_default: false,
              ...entry,
            })),
          },
        ],
      });
      mock.spawnSubagent.mockResolvedValue(true);
      render(<DelegateDialog thread={thread({ harness: "codex", model: "gpt-atlas-only" })} />);
      fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Port it" } });
      const picker = await waitFor(() => screen.getByRole("combobox", { name: /Host/ }));
      fireEvent.pointerDown(picker, { button: 0, ctrlKey: false, pointerType: "mouse" });
      fireEvent.click(await screen.findByRole("option", { name: /NAS/ }));
      await waitFor(() =>
        expect(mock.request).toHaveBeenCalledWith(
          expect.objectContaining({ type: "list_harness_models", harness: "codex" }),
        ),
      );
    }

    afterEach(() => mock.request.mockReset());

    it("starts on that computer's default when it doesn't offer the parent's model", async () => {
      await delegateToNas([{ id: "gpt-nas-a" }, { id: "gpt-nas-b", is_default: true }]);
      // The list arrived: the field shows NAS's own default, not atlas's model.
      const field = await screen.findByLabelText(/Model/);
      await waitFor(() => expect((field as HTMLInputElement).value).toBe("gpt-nas-b"));
      fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
      await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
      const sent = mock.spawnSubagent.mock.calls[0]?.[0];
      expect(sent).toMatchObject({ host: "host_nas", harness: "codex" });
      // Untouched: NAS's own default, said explicitly; never atlas's model.
      expect(sent.model).not.toBe("gpt-atlas-only");
      expect(sent.model).toBe("default");
    });

    it("sends the model it shows when that computer lists a proxy's catalogue", async () => {
      // A CLIProxyAPI profile has no default of its own: that computer refuses
      // the placeholder, so the model shown is the one sent.
      await delegateToNas([{ id: "gpt-proxy-a" }, { id: "gpt-proxy-b" }], {
        kind: "proxy",
        profile_id: "prof_nas",
      });
      const field = await screen.findByLabelText(/Model/);
      await waitFor(() => expect((field as HTMLInputElement).value).toBe("gpt-proxy-a"));
      fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
      await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
      expect(mock.spawnSubagent.mock.calls[0]?.[0]).toMatchObject({
        host: "host_nas",
        model: "gpt-proxy-a",
      });
    });

    it("keeps the parent's model when that computer offers it", async () => {
      await delegateToNas([{ id: "gpt-nas-a", is_default: true }, { id: "gpt-atlas-only" }]);
      const field = await screen.findByLabelText(/Model/);
      await waitFor(() => expect((field as HTMLInputElement).value).toBe("gpt-atlas-only"));
      fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
      await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
      expect(mock.spawnSubagent.mock.calls[0]?.[0]).toMatchObject({
        host: "host_nas",
        model: "gpt-atlas-only",
      });
    });
  });

  it("asks another computer for a new folder, and runs it shared", async () => {
    Object.assign(mock.state, {
      focus: "local",
      daemonMachineId: "m_atlas",
      machines: { "machine:m_studio": { name: "Studio" } },
      elsewhere: {
        "machine:m_studio": {
          localHostId: "host_studio",
          daemonMachineId: "m_studio",
          connection: { status: "online" },
          daemonHosts: [],
          hosts: {
            host_studio: {
              host_id: "host_studio",
              name: "studio",
              online: true,
              harnesses: ["claude_code"],
            },
          },
        },
      },
    });
    mock.projects.byMachine = {
      "machine:m_studio": {
        loaded: true,
        failed: false,
        host: "host_studio",
        home: null,
        projects: [],
      },
    };
    mock.spawnSubagent.mockResolvedValue(true);
    render(<DelegateDialog thread={thread()} />);
    fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Scratch work" } });
    const picker = await waitFor(() => screen.getByRole("combobox", { name: /Host/ }));
    fireEvent.pointerDown(picker, { button: 0, ctrlKey: false, pointerType: "mouse" });
    fireEvent.click(await screen.findByRole("option", { name: /Studio/ }));
    const folder = await screen.findByRole("combobox", { name: /Project on Studio/ });
    fireEvent.pointerDown(folder, { button: 0, ctrlKey: false, pointerType: "mouse" });
    fireEvent.click(await screen.findByRole("option", { name: /New folder there/ }));
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
    await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
    expect(mock.spawnSubagent.mock.calls[0]?.[0]).toMatchObject({
      host: "host_studio",
      workspace: ":new",
      isolation: "shared",
    });
  });

  it("offers no launch choices to an older daemon and says to update it", () => {
    render(<DelegateDialog thread={thread({ runtime_mode: "auto_accept_edits" })} />);
    const permissions = document.querySelector("[data-delegate-permissions]");
    expect(permissions?.textContent).toContain("Inherited from this thread · Auto-accept edits");
    expect(permissions?.textContent).toContain("Update rein on atlas");
    expect(screen.queryByRole("combobox", { name: /Permissions/ })).toBeNull();
    expect(screen.queryByLabelText("Title")).toBeNull();
    expect(screen.queryByLabelText("Role")).toBeNull();
  });

  describe("on a daemon that reads launch choices", () => {
    const agent = {
      id: "deepseek",
      name: "DeepSeek",
      command: "deepseek",
      env: {},
      working_dir: { kind: "thread_workspace" },
      installed: true,
      models: [{ id: "deep-1", name: "Deep 1" }],
      modes: [{ id: "ask", name: "Ask" }],
      efforts: [],
    };

    /** Claude and Codex installed here, and `agents` configured and already checked. */
    function harnesses(agents: Partial<typeof agent>[] = []) {
      const rows = (["claude_code", "codex"] as const).map((harness) => ({
        harness,
        installed: "1.0.0",
      }));
      const configured = agents.map((overrides) => ({ ...agent, ...overrides }));
      resetHarnessStoreForTests({
        rows,
        loaded: true,
        agents: configured,
        agentsLoaded: true,
        probes: Object.fromEntries(
          configured.map((entry) => [
            entry.id,
            {
              id: entry.id,
              installed: true,
              models: entry.models,
              modes: entry.modes,
              efforts: [],
            },
          ]),
        ),
      } as unknown as Partial<HarnessState>);
    }

    async function pick(name: RegExp, option: RegExp) {
      const picker = screen.getByRole("combobox", { name });
      fireEvent.pointerDown(picker, { button: 0, ctrlKey: false, pointerType: "mouse" });
      fireEvent.click(await screen.findByRole("option", { name: option }));
    }

    async function submitted() {
      fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
      await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
      return mock.spawnSubagent.mock.calls[0]?.[0];
    }

    beforeEach(() => {
      mock.launch.supported = true;
      mock.state.hosts = {
        host_a: {
          host_id: "host_a",
          name: "atlas",
          online: true,
          harnesses: ["claude_code", "codex"],
        },
      };
      mock.spawnSubagent.mockResolvedValue(true);
    });

    it("sends the title, the role and a stricter mode", async () => {
      harnesses();
      render(<DelegateDialog thread={thread()} />);
      fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Audit retries" } });
      fireEvent.change(screen.getByLabelText("Title"), { target: { value: "Retry audit" } });
      fireEvent.change(screen.getByLabelText("Role"), { target: { value: "reviewer" } });
      await pick(/Permissions/, /Approval required/);
      expect((await submitted()).launch).toEqual({
        title: "Retry audit",
        role: "reviewer",
        mode: "approval_required",
      });
    });

    it("sends nothing the person did not choose", async () => {
      harnesses();
      render(<DelegateDialog thread={thread()} />);
      fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Audit retries" } });
      expect((await submitted()).launch).toEqual({});
    });

    it("asks again rather than drop plan mode for a harness without one", async () => {
      harnesses();
      render(<DelegateDialog thread={thread()} />);
      fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Plan the port" } });
      await pick(/Permissions/, /^Plan/);
      await pick(/Harness/, /Codex/);
      const submit = screen.getByRole("button", { name: "Delegate" }) as HTMLButtonElement;
      await waitFor(() => expect(submit.disabled).toBe(true));
      await pick(/Harness/, /Claude/);
      await waitFor(() => expect(submit.disabled).toBe(false));
      expect((await submitted()).launch).toEqual({ plan: true });
    });

    it("runs the child on a configured agent, in a mode that agent has", async () => {
      harnesses([{}, { id: "gone", name: "Gone", installed: false }]);
      render(<DelegateDialog thread={thread()} />);
      fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Audit retries" } });
      await pick(/Harness/, /DeepSeek/);
      // It has no full access: the next stricter mode it has is shown and sent.
      await screen.findByRole("combobox", { name: /Permissions: Approval required/ });
      expect(await submitted()).toMatchObject({
        harness: "acp",
        launch: { mode: "approval_required", agent_id: "deepseek" },
      });
    });

    it("starts on the parent's own agent and shares a fixed folder", async () => {
      harnesses([{ working_dir: { kind: "fixed_path" } }]);
      render(
        <DelegateDialog
          thread={thread({
            harness: "acp",
            agent_id: "deepseek",
            model: "deep-1",
            runtime_mode: "approval_required",
          })}
        />,
      );
      fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Audit retries" } });
      expect(await submitted()).toMatchObject({
        harness: "acp",
        model: "deep-1",
        isolation: "shared",
        launch: { agent_id: "deepseek" },
      });
    });
  });

  it("says in the dialog why the subagent was refused, and keeps the draft", async () => {
    resetHarnessStoreForTests({
      loaded: true,
      rows: [
        {
          harness: "claude_code",
          installed: "1.0.0",
          latest: null,
          update_available: false,
          method: { kind: "unavailable" },
          path: null,
        },
      ],
    });
    const refusal = "This thread has 2 subagents at work, and this computer allows 2 at once.";
    mock.spawnSubagent.mockImplementation(async () => {
      mock.subagents.error = refusal;
      return false;
    });
    render(<DelegateDialog thread={thread()} />);
    const task = await screen.findByRole("textbox", { name: "Task" });
    fireEvent.change(task, { target: { value: "Review the diff" } });
    fireEvent.keyDown(task, { key: "Enter", metaKey: true });
    expect((await screen.findByRole("alert")).textContent).toBe(refusal);
    expect((task as HTMLTextAreaElement).value).toBe("Review the diff");
    expect(mock.closeDelegate).not.toHaveBeenCalled();
  });

  it("keeps the task, summary and budget when the parent summary refreshes", () => {
    const view = render(<DelegateDialog thread={thread()} />);

    fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Reproduce the race" } });
    fireEvent.change(screen.getByLabelText("Max turns"), { target: { value: "12" } });
    fireEvent.change(screen.getByLabelText("Context summary"), {
      target: { value: "the auth test flakes" },
    });

    // A parent summary refresh: same identity, new activity, usage and title.
    view.rerender(
      <DelegateDialog
        thread={thread({
          title: "Parent thread (renamed)",
          last_activity: "2026-01-01T00:05:00.000Z",
          agent_state: "thinking",
          usage: { ...emptyUsage, input_tokens: 120 },
        })}
      />,
    );

    expect((screen.getByLabelText("Task") as HTMLTextAreaElement).value).toBe("Reproduce the race");
    expect((screen.getByLabelText("Max turns") as HTMLInputElement).value).toBe("12");
    expect((screen.getByLabelText("Context summary") as HTMLInputElement).value).toBe(
      "the auth test flakes",
    );
  });
});
