// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { CommandPalette } from "@/components/dialogs/CommandPalette";
import { resetModelStoreForTests } from "@/features/models/modelStore";
import type { HarnessModelCatalog, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { SwitchHarnessResult } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { HarnessSwitch, HarnessSwitchCommand } from "./HarnessSwitch";
import { ThreadControls } from "./ThreadControls";

await ensureNamespaces(["commands", "composer", "dialogs", "settings", "thread"]);

const mock = vi.hoisted(() => ({
  switchThreadHarness: vi.fn(async (): Promise<SwitchHarnessResult> => ({ ok: true, dropped: [] })),
  setThreadModel: vi.fn(async () => true),
  pushToast: vi.fn(),
  phone: false,
  rows: [
    { harness: "claude_code", installed: "2.1.0" },
    { harness: "codex", installed: "0.171.0" },
  ],
  agents: [] as { id: string; name: string; installed: boolean; models: { id: string }[] }[],
  state: {
    focus: null as string | null,
    connection: { status: "online" },
    hosts: {},
    threads: {} as Record<string, ThreadSummary>,
    logs: {},
    ui: {
      paletteOpen: true,
      route: { kind: "thread", threadId: "th_1" },
      selectedThreadId: "th_1",
      layout: { sidebarOpen: true, panelOpen: false, terminalOpen: false },
    },
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  switchThreadHarness: mock.switchThreadHarness,
  setThreadModel: mock.setThreadModel,
  pushToast: mock.pushToast,
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  // The real palette's actions and state reads.
  closePalette: vi.fn(),
  getClient: () => ({ request: vi.fn(async () => ({ type: "forge_repos", repos: [] })) }),
  interruptThread: vi.fn(),
  navigate: vi.fn(),
  openLinkPullRequest: vi.fn(),
  openNewThread: vi.fn(),
  openShortcuts: vi.fn(),
  openThread: vi.fn(),
  answerableApprovalIn: () => null,
  respondApproval: vi.fn(),
  setPanelTab: vi.fn(),
  setThreadAutoSettle: vi.fn(),
  snoozeThread: vi.fn(),
  threadArchiveFor: () => false,
  threadLifecycleSupported: () => true,
  threadDaemonNow: (_id: string, now: number) => now,
  toggleSettle: vi.fn(),
  wakeThread: vi.fn(),
  togglePanel: vi.fn(),
  togglePin: vi.fn(),
  toggleSidebar: vi.fn(),
  toggleTerminal: vi.fn(),
  toggleTheme: vi.fn(),
  toggleView: vi.fn(),
}));

vi.mock("@/features/harnesses/harnessStore", () => ({
  useHarnesses: (
    selector: (state: { rows: unknown[]; agents: unknown[]; loaded: boolean }) => unknown,
  ) => selector({ rows: mock.rows, agents: mock.agents, loaded: true }),
  useHarnessVersions: () => undefined,
  useAcpAgents: () => undefined,
}));

vi.mock("@/features/proxy/proxyStore", () => ({
  useProxyCatalog: () => undefined,
  useProxy: () => undefined,
  proxyModelsFor: () => [],
  useProxyModels: () => () => [],
}));

vi.mock("@/hooks/use-media-query", () => ({ useIsPhone: () => mock.phone }));

function summary(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: "th_1",
    parent_thread_id: null,
    host: "host_1",
    harness: "claude_code",
    title: "A thread",
    workspace_path: "/w",
    model: "model-a",
    runtime_mode: "plan",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00Z",
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    limit: null,
    queued_count: 0,
    queue_revision: 0,
    rewind: "native",
    file_rewind: false,
    steer: true,
    ...overrides,
  };
}

/** Codex as the daemon detected it: its models, its own default marked. */
const CODEX: HarnessModelCatalog = {
  harness: "codex",
  status: "ready",
  models: [
    { id: "model-c", display_name: "Model C", description: null, is_default: true, efforts: [] },
    { id: "model-d", display_name: "Model D", description: null, is_default: false, efforts: [] },
  ],
  source: { kind: "harness" },
  fetched_at: "2026-11-28T00:00:00.000Z",
  error: null,
  refreshing: false,
  revision: 1,
};

beforeAll(installPopupStubs);

beforeEach(() => {
  resetModelStoreForTests({ catalogs: { codex: CODEX }, loaded: true });
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  mock.agents = [];
  mock.phone = false;
  mock.state.threads = {};
  mock.state.focus = null;
  window.localStorage.clear();
});

function openSwitch() {
  fireEvent.click(screen.getByRole("button", { name: /Switch harness/i }));
  return screen.getByRole("dialog", { name: "Switch harness" });
}

/** The models one target's group lists, by their visible text. */
function modelsUnder(name: string): string[] {
  return within(screen.getByRole("group", { name }))
    .getAllByRole("option")
    .map((row) => row.textContent ?? "");
}

describe("HarnessSwitch", () => {
  it("moves the thread to the model picked under another installed harness", async () => {
    mock.switchThreadHarness.mockResolvedValueOnce({
      ok: true,
      dropped: [{ setting: "runtime_mode", value: "plan" }],
    });
    const { rerender } = render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    // Only the other installed harness is offered.
    expect(screen.queryByRole("group", { name: "Claude Code" })).toBeNull();
    fireEvent.click(screen.getByRole("option", { name: /Model C/ }));
    expect(mock.switchThreadHarness).toHaveBeenCalledWith("th_1", "codex", "model-c", null);
    await waitFor(() =>
      expect(mock.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          variant: "success",
          title: "Switched to Codex.",
          // The picker's own label for the mode, not a slug with a suffix.
          description: expect.stringContaining("Dropped Plan;"),
        }),
      ),
    );
    rerender(<HarnessSwitch summary={summary({ harness: "codex", model: "model-c" })} />);
    const selected = screen.getByRole("option", { name: /Model C/, selected: true });
    expect(selected.hasAttribute("data-current")).toBe(true);
    expect(screen.getByRole("combobox").getAttribute("aria-activedescendant")).toBe(selected.id);
    fireEvent.click(selected);
    expect(mock.setThreadModel).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("option", { name: /Model D/ }));
    expect(mock.setThreadModel).toHaveBeenCalledWith("th_1", "model-d");
    expect(mock.switchThreadHarness).toHaveBeenCalledTimes(1);
  });

  it("checks a switch immediately and sends only the last pick behind the handoff", async () => {
    const switching = Promise.withResolvers<SwitchHarnessResult>();
    mock.switchThreadHarness.mockReturnValueOnce(switching.promise);
    render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    const c = screen.getByRole("option", { name: /Model C/ });
    const d = screen.getByRole("option", { name: /Model D/ });
    fireEvent.click(c);
    expect(c.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(d);
    fireEvent.click(c);
    expect(c.getAttribute("aria-checked")).toBe("true");
    expect(mock.switchThreadHarness).toHaveBeenCalledTimes(1);
    expect(mock.setThreadModel).not.toHaveBeenCalled();
    await act(async () => switching.resolve({ ok: true, dropped: [] }));
    expect(mock.setThreadModel).not.toHaveBeenCalled();
    expect(c.getAttribute("aria-checked")).toBe("true");
  });

  it("serializes a second choice and uses the acknowledged harness before its summary arrives", async () => {
    const switching = Promise.withResolvers<SwitchHarnessResult>();
    mock.switchThreadHarness.mockReturnValueOnce(switching.promise);
    const thread = summary();
    render(
      <>
        <HarnessSwitch summary={thread} />
        <ThreadControls summary={thread} />
      </>,
    );
    openSwitch();
    fireEvent.click(screen.getByRole("option", { name: /Model C/ }));
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    // The composer shares the pending choice even after the header closes.
    fireEvent.click(screen.getByRole("button", { name: /^Model:\s*Model C/ }));
    const d = screen.getByRole("option", { name: /Model D/ });
    fireEvent.click(d);
    expect(mock.switchThreadHarness).toHaveBeenCalledTimes(1);
    expect(mock.setThreadModel).not.toHaveBeenCalled();
    expect(d.getAttribute("aria-checked")).toBe("true");
    await act(async () => switching.resolve({ ok: true, dropped: [] }));
    expect(mock.setThreadModel).toHaveBeenCalledWith("th_1", "model-d");
    expect(mock.switchThreadHarness).toHaveBeenCalledTimes(1);
  });

  it("waits for the handoff reply even if its summary arrives first and the panel closes", async () => {
    mock.state.focus = "machine:laptop";
    const switching = Promise.withResolvers<SwitchHarnessResult>();
    mock.switchThreadHarness.mockReturnValueOnce(switching.promise);
    const { rerender, unmount } = render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    fireEvent.click(screen.getByRole("option", { name: /Model C/ }));
    rerender(<HarnessSwitch summary={summary({ harness: "codex", model: "model-c" })} />);
    fireEvent.click(screen.getByRole("option", { name: /Model D/ }));
    expect(mock.setThreadModel).not.toHaveBeenCalled();
    unmount();
    mock.state.focus = "machine:desktop";
    await act(async () => switching.resolve({ ok: true, dropped: [] }));
    expect(mock.setThreadModel).toHaveBeenCalledWith("th_1@@machine:laptop", "model-d");
    expect(mock.switchThreadHarness).toHaveBeenCalledTimes(1);
  });

  it("keeps C → D → C even when both model summaries arrive late", async () => {
    const change = Promise.withResolvers<boolean>();
    mock.setThreadModel.mockReturnValueOnce(change.promise);
    const { rerender } = render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    const c = screen.getByRole("option", { name: /Model C/ });
    const d = screen.getByRole("option", { name: /Model D/ });
    await act(async () => fireEvent.click(c));
    const update = (model: string) =>
      rerender(<HarnessSwitch summary={summary({ harness: "codex", model })} />);
    update("model-c");
    fireEvent.click(d);
    expect(d.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(c);
    expect(c.getAttribute("aria-checked")).toBe("true");
    expect(mock.setThreadModel).toHaveBeenCalledTimes(1);
    await act(async () => change.resolve(true));
    expect(mock.setThreadModel.mock.calls).toEqual([
      ["th_1", "model-d"],
      ["th_1", "model-c"],
    ]);
    update("model-d");
    expect(c.getAttribute("aria-checked")).toBe("true");
    update("model-c");
    expect(c.getAttribute("aria-checked")).toBe("true");
    expect(mock.switchThreadHarness).toHaveBeenCalledTimes(1);
  });

  it("restores the confirmed model on refusal", async () => {
    const change = Promise.withResolvers<boolean>();
    mock.setThreadModel.mockReturnValueOnce(change.promise);
    const { rerender } = render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    const c = screen.getByRole("option", { name: /Model C/ });
    await act(async () => fireEvent.click(c));
    rerender(<HarnessSwitch summary={summary({ harness: "codex", model: "model-c" })} />);
    fireEvent.click(screen.getByRole("option", { name: /Model D/ }));
    expect(c.getAttribute("aria-checked")).toBe("false");
    await act(async () => change.resolve(false));
    expect(c.getAttribute("aria-checked")).toBe("true");
  });

  it("says the thread continues from a handoff, not a summary", () => {
    render(<HarnessSwitch summary={summary()} />);
    const dialog = openSwitch();
    expect(dialog.textContent).toContain("handoff");
    expect(dialog.textContent).not.toContain("summary");
  });

  it("lists what the target detected, with no Default placeholder", () => {
    render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    const models = modelsUnder("Codex");
    expect(models).toHaveLength(2);
    expect(models[0]).toContain("Model C");
    expect(models[1]).toContain("Model D");
    expect(models.join(" ")).not.toContain("Default");
  });

  it("follows the target's list when it arrives after the panel opened", () => {
    resetModelStoreForTests({ catalogs: {}, loaded: true });
    render(<HarnessSwitch summary={summary()} />);
    const dialog = openSwitch();
    expect(screen.queryAllByRole("option")).toHaveLength(0);
    expect(dialog.textContent).toContain("Codex listed no models yet");
    act(() => {
      resetModelStoreForTests({ catalogs: { codex: CODEX }, loaded: true });
    });
    expect(modelsUnder("Codex")[0]).toContain("Model C");
  });

  it("switches with a typed model id when nothing is detected for the target", () => {
    resetModelStoreForTests({ catalogs: {}, loaded: true });
    render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    fireEvent.change(screen.getByRole("combobox", { name: "Model for the new harness" }), {
      target: { value: "my-model" },
    });
    fireEvent.click(screen.getByRole("option", { name: /Use “my-model”/ }));
    expect(mock.switchThreadHarness).toHaveBeenCalledWith("th_1", "codex", "my-model", null);
  });

  it("moves the thread to an agent that names no models, with no model", async () => {
    mock.switchThreadHarness.mockResolvedValueOnce({ ok: true, dropped: [] });
    mock.agents = [{ id: "solo", name: "Solo", installed: true, models: [] }];
    // Its list was read successfully and is empty.
    resetModelStoreForTests({
      catalogs: {
        codex: CODEX,
        "acp:solo": { ...CODEX, harness: "acp", agent_id: "solo", models: [] },
      },
      loaded: true,
    });
    render(<HarnessSwitch summary={summary()} />);
    const dialog = openSwitch();
    expect(dialog.textContent).toContain("ACP · Solo names no models and picks its own.");
    expect(dialog.textContent).not.toContain("ACP · Solo listed no models yet");
    fireEvent.click(screen.getByRole("button", { name: "Use ACP · Solo" }));
    await waitFor(() =>
      expect(mock.switchThreadHarness).toHaveBeenCalledWith("th_1", "acp", "default", "solo"),
    );
  });

  it("offers no such action for an agent whose list failed", () => {
    mock.agents = [{ id: "solo", name: "Solo", installed: true, models: [] }];
    resetModelStoreForTests({
      catalogs: {
        codex: CODEX,
        "acp:solo": {
          ...CODEX,
          harness: "acp",
          agent_id: "solo",
          status: "error",
          error: "handshake failed",
          models: [],
        },
      },
      loaded: true,
    });
    render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    expect(screen.queryByRole("button", { name: "Use ACP · Solo" })).toBeNull();
  });

  it("lists an ACP target's own models, never a sibling agent's", () => {
    mock.agents = [
      { id: "agent-a", name: "Agent A", installed: true, models: [{ id: "model-a" }] },
      { id: "agent-b", name: "Agent B", installed: true, models: [{ id: "model-b" }] },
    ];
    // A thread on agent A reported these to the host. Agent B must not offer
    // them just because it is also an ACP agent on the same host.
    mock.state.threads = {
      th_a: summary({
        thread_id: "th_a",
        harness: "acp",
        agent_id: "agent-a",
        host: "host_1",
        model: "model-a",
        models: ["model-a", "model-a-old"],
      }),
    };
    // Each agent's list as the daemon serves it from the agent's stored probe.
    const agentList = (id: string, model: string): HarnessModelCatalog => ({
      ...CODEX,
      harness: "acp",
      agent_id: id,
      models: [
        { id: model, display_name: null, description: null, is_default: false, efforts: [] },
      ],
    });
    resetModelStoreForTests({
      catalogs: {
        codex: CODEX,
        "acp:agent-a": agentList("agent-a", "model-a"),
        "acp:agent-b": agentList("agent-b", "model-b"),
      },
      loaded: true,
    });
    render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    const models = modelsUnder("ACP · Agent B");
    expect(models).toEqual([expect.stringContaining("model-b")]);
    fireEvent.click(
      within(screen.getByRole("group", { name: "ACP · Agent B" })).getByRole("option"),
    );
    expect(mock.switchThreadHarness).toHaveBeenCalledWith("th_1", "acp", "model-b", "agent-b");
  });

  it("shows a refusal in the panel instead of pretending the switch happened", async () => {
    mock.switchThreadHarness.mockResolvedValueOnce({
      ok: false,
      message: "this thread is still working",
      hint: "Wait for the turn to finish, then switch harness.",
    });
    render(<HarnessSwitch summary={summary()} />);
    openSwitch();
    fireEvent.click(screen.getByRole("option", { name: /^Model C/ }));
    const alert = await screen.findByRole("alert");
    expect(screen.getByRole("option", { name: /^Model C/ }).getAttribute("aria-checked")).toBe(
      "false",
    );
    expect(alert.textContent).toContain("this thread is still working");
    expect(alert.textContent).toContain("Wait for the turn to finish");
    expect(screen.getByRole("dialog", { name: "Switch harness" })).toBeTruthy();
  });

  it("keeps the phone sheet open on selection until Done restores focus", async () => {
    mock.phone = true;
    const { rerender } = render(<HarnessSwitch summary={summary()} />);
    const trigger = screen.getByRole("button", { name: /Switch harness/i });
    const dialog = openSwitch();
    expect(dialog.className).toContain("q-ph-sheet");
    expect(dialog.className).toContain("q-switch-sheet");
    // The phone gets a Done button, not a desktop popover.
    expect(screen.queryByRole("button", { name: "Done" })).not.toBeNull();
    expect(dialog.textContent).toContain("Codex");
    await act(async () => fireEvent.click(screen.getByRole("option", { name: /Model D/ })));
    rerender(<HarnessSwitch summary={summary({ harness: "codex", model: "model-d" })} />);
    expect(within(dialog).getByRole("option", { name: /Model D/, selected: true })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });

  it("asks for a switch from the command palette", () => {
    globalThis.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    } as unknown as typeof ResizeObserver;
    Element.prototype.scrollIntoView = vi.fn();
    mock.state.threads = { th_1: summary() };
    const heard = vi.fn();
    window.addEventListener("rein:switch-harness", heard);
    render(<CommandPalette />);
    fireEvent.click(screen.getByText("Switch harness…"));
    expect(heard).toHaveBeenCalledTimes(1);
    window.removeEventListener("rein:switch-harness", heard);
  });

  it("opens the switch panel for the focused thread without a thread header", () => {
    mock.state.threads = { th_1: summary() };
    // No ThreadHeader anywhere: the palette's surface must still reach the
    // thread the shell is showing.
    render(<HarnessSwitchCommand />);
    fireEvent(window, new CustomEvent("rein:switch-harness"));
    const dialog = screen.getByRole("dialog", { name: "Switch harness" });
    expect(dialog.textContent).toContain("Codex");
    expect(screen.getByRole("combobox", { name: "Model for the new harness" })).toBeTruthy();
  });
});
