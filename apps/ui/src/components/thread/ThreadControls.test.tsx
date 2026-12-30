// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { resetModelStoreForTests } from "@/features/models/modelStore";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { noteTurnGap, noteTurnMode } from "@/lib/store/turnModes";
import { installPopupStubs } from "@/test/popups";
import { ThreadControls } from "./ThreadControls";

await ensureNamespaces(["composer", "dialogs", "settings", "thread"]);

const mock = vi.hoisted(() => ({
  actions: {
    setThreadFast: vi.fn(async () => true),
    setThreadModel: vi.fn(async () => true),
    setThreadReasoningEffort: vi.fn(async () => true),
    setThreadRuntimeMode: vi.fn(async (_threadId: string, _mode: string) => true),
    switchThreadHarness: vi.fn(
      async (): Promise<{ ok: true; dropped: { setting: string; value: string }[] }> => ({
        ok: true,
        dropped: [],
      }),
    ),
    pushToast: vi.fn(),
  },
  agents: [] as {
    id: string;
    name?: string;
    installed?: boolean;
    modes: { id: string }[];
    models: { id: string }[];
    efforts?: string[];
  }[],
  /** The host's harness rows; the rail lists the other harnesses once loaded. */
  rows: [] as { harness: string; installed: string | null }[],
  loaded: false,
  proxyModels: [] as { id: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  setThreadFast: mock.actions.setThreadFast,
  setThreadModel: mock.actions.setThreadModel,
  setThreadReasoningEffort: mock.actions.setThreadReasoningEffort,
  setThreadRuntimeMode: mock.actions.setThreadRuntimeMode,
  switchThreadHarness: mock.actions.switchThreadHarness,
  pushToast: mock.actions.pushToast,
  useApp: (
    selector: (state: {
      threads: Record<string, never>;
      ui: { newThreadOpen: boolean };
    }) => unknown,
  ) => selector({ threads: {}, ui: { newThreadOpen: false } }),
}));

vi.mock("@/features/harnesses/harnessStore", () => ({
  useHarnesses: (
    selector: (state: { agents: unknown; rows: unknown; loaded: boolean }) => unknown,
  ) => selector({ agents: mock.agents, rows: mock.rows, loaded: mock.loaded }),
  useHarnessVersions: () => undefined,
  useAcpAgents: () => undefined,
}));

/** Re-renders subscribers after a test replaces `mock.proxyModels`, as the store does. */
const proxyListeners = new Set<() => void>();
function setProxyModels(models: { id: string }[]) {
  mock.proxyModels = models;
  for (const listener of proxyListeners) listener();
}

vi.mock("@/features/proxy/proxyStore", async () => {
  const { useSyncExternalStore } = await import("react");
  return {
    useProxyCatalog: () => undefined,
    useProxy: () => undefined,
    useProxyModels: () => {
      const models = useSyncExternalStore(
        (listener) => {
          proxyListeners.add(listener);
          return () => proxyListeners.delete(listener);
        },
        () => mock.proxyModels,
      );
      return () => models;
    },
  };
});

function summary(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: "th_1",
    parent_thread_id: null,
    host: "host_1",
    harness: "claude_code",
    title: "A thread",
    workspace_path: "/w",
    model: "claude-sonnet-5-5",
    runtime_mode: "approval_required",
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
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    queued_count: 0,
    queue_revision: 0,
    steer: true,
    ...overrides,
  };
}

beforeAll(installPopupStubs);

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  resetModelStoreForTests({ loaded: true });
  mock.proxyModels = [];
  mock.agents = [];
  mock.rows = [];
  mock.loaded = false;
  window.localStorage.clear();
});

/** Opens a menu trigger the way a mouse does. */
function press(trigger: HTMLElement) {
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
}

const permissionTrigger = () => screen.getByRole("button", { name: /^Permissions:/ });
const modelTrigger = () => screen.getByRole("button", { name: /^Model:/ });

/** Opens the model panel (model, reasoning level, speed) and returns it. */
function openModelPanel(): HTMLElement {
  fireEvent.click(modelTrigger());
  const panel = document.querySelector<HTMLElement>("[data-model-selector]");
  if (!panel) throw new Error("the model panel did not open");
  return panel;
}

/** The panel's reasoning levels, or null when the model offers none. */
function effortGroup(): HTMLElement | null {
  return screen.queryByRole("group", { name: "Reasoning effort" });
}

function levelsOffered(): (string | null)[] {
  const group = effortGroup();
  if (!group) throw new Error("no reasoning levels");
  return within(group)
    .getAllByRole("button")
    .map((row) => row.textContent);
}

const level = (name: string) =>
  within(effortGroup() ?? document.body).getByRole("button", { name });
const speedRow = () => screen.queryByRole("radiogroup", { name: "Speed" });
const fastOption = () => screen.getByRole("radio", { name: /Fast/ });

describe("ThreadControls", () => {
  it("shows the model, and names the mode only when it differs from the default", () => {
    render(<ThreadControls summary={summary({ runtime_mode: "full_access" })} />);
    expect(modelTrigger().textContent).toContain("claude-sonnet-5-5");
    expect(permissionTrigger().textContent).toBe("Full access");
    cleanup();

    render(<ThreadControls summary={summary()} />);
    // The default mode is a quiet glyph, still named for screen readers.
    expect(permissionTrigger().textContent).toBe("");
    expect(permissionTrigger().getAttribute("aria-label")).toBe("Permissions: Approval required");
  });

  it("changes the permission mode from its segmented row", () => {
    render(<ThreadControls summary={summary()} />);
    press(permissionTrigger());
    const row = screen.getByRole("group", { name: "Permission mode" });
    expect(
      within(row)
        .getAllByRole("menuitemradio")
        .map((item) => item.getAttribute("aria-label")),
    ).toEqual(["Approval required", "Auto-accept edits", "Plan", "Full access"]);
    fireEvent.click(within(row).getByRole("menuitemradio", { name: "Plan" }));
    expect(mock.actions.setThreadRuntimeMode).toHaveBeenCalledWith("th_1", "plan");
  });

  describe("a permission mode on its way", () => {
    /** Picks a mode, whose answer the test gives. */
    function pick(name: string) {
      let answer: (taken: boolean) => void = () => {};
      mock.actions.setThreadRuntimeMode.mockReturnValueOnce(
        new Promise<boolean>((resolve) => {
          answer = resolve;
        }),
      );
      press(permissionTrigger());
      fireEvent.click(screen.getByRole("menuitemradio", { name }));
      return (taken: boolean) => act(async () => answer(taken));
    }
    // Also while its menu is open, which hides the page from the roles.
    const trigger = () => document.querySelector<HTMLElement>("[data-permission-trigger]");
    const named = () => trigger()?.getAttribute("aria-label");
    const pendingMark = () => trigger()?.getAttribute("data-pending") ?? null;
    const announced = () =>
      [...document.querySelectorAll('[aria-live="polite"]')].map((region) => region.textContent);

    it("names the mode in force until the computer confirms the other", async () => {
      const own = summary({ thread_id: "th_ask", runtime_mode: "full_access" });
      const { rerender } = render(<ThreadControls summary={own} />);
      const answer = pick("Plan");
      // The stricter mode is not in force yet, and nothing says it is.
      expect(named()).toBe("Permissions: Full access · Changing to Plan…");
      expect(trigger()?.textContent).toBe("Full access");
      expect(pendingMark()).toBe("plan");
      // The busy mark stands in for the icon: one mark, never one more.
      expect(trigger()?.querySelectorAll("svg")).toHaveLength(1);
      expect(trigger()?.querySelector("svg.q-spin.s14")).not.toBeNull();
      // The focus is back on the control: its name is read, and nothing says it again.
      expect(announced().filter(Boolean)).toEqual([]);
      press(permissionTrigger());
      const checked = (name: string) =>
        screen.getByRole("menuitemradio", { name }).getAttribute("aria-checked");
      expect([checked("Full access"), checked("Plan")]).toEqual(["true", "false"]);
      expect(document.querySelector("[data-asked-mode]")?.textContent).toBe("Plan");
      const described = screen
        .getByRole("menuitemradio", { name: "Plan" })
        .getAttribute("aria-describedby");
      expect(described?.split(" ").map((id) => document.getElementById(id)?.textContent)).toContain(
        "Changing to Plan…",
      );

      // Taken, but the thread itself does not say so yet.
      await answer(true);
      expect(named()).toBe("Permissions: Full access · Changing to Plan…");
      rerender(<ThreadControls summary={{ ...own, runtime_mode: "plan" }} />);
      expect(named()).toBe("Permissions: Plan");
      expect(pendingMark()).toBeNull();
      // It is over: another device's change is no reason to show it again.
      rerender(<ThreadControls summary={own} />);
      expect(named()).toBe("Permissions: Full access");
    });

    it("says maybe, and claims no mode, when part of the running turn was missed", () => {
      const own = summary({
        thread_id: "th_gap",
        harness: "codex",
        agent_state: "thinking",
        active_turn_id: "turn_1",
      });
      noteTurnMode("th_gap", own);
      render(<ThreadControls summary={own} />);
      expect(named()).toBe("Permissions: Approval required");
      act(() => noteTurnGap(null, {}));
      expect(trigger()?.textContent).toBe("Maybe Full access");
      expect(named()).toMatch(/^Permissions: Maybe Full access · rein was disconnected/);
      expect(named()).toContain("The thread is set to Approval required.");
    });

    it("is read out where the phone's one row has no control to name it", () => {
      mock.actions.setThreadRuntimeMode.mockReturnValueOnce(new Promise<boolean>(() => {}));
      render(<ThreadControls summary={summary({ thread_id: "th_row" })} permission="hidden" />);
      expect(announced()).toEqual([""]);
      act(() => {
        window.dispatchEvent(new CustomEvent("rein:permissions"));
      });
      fireEvent.click(screen.getByRole("menuitemradio", { name: "Plan" }));
      expect(trigger()?.getAttribute("aria-hidden")).toBe("true");
      expect(announced()).toEqual(["Changing to Plan…"]);
    });

    it("goes on naming the mode the running turn may still have, once the change is saved", () => {
      const before = summary({
        thread_id: "th_turn",
        harness: "codex",
        runtime_mode: "full_access",
        agent_state: "thinking",
        active_turn_id: "turn_1",
      });
      const after = { ...before, runtime_mode: "approval_required" as const };
      noteTurnMode("th_turn", before);
      const { rerender } = render(<ThreadControls summary={before} />);
      act(() => noteTurnMode("th_turn", after));
      rerender(<ThreadControls summary={after} />);
      expect(named()).toBe("Permissions: Full access · Approval required from the next turn");
      expect(trigger()?.textContent).toBe("Full access");
      // Nothing is on its way, so nothing is busy.
      expect(trigger()?.querySelector(".q-spin")).toBeNull();
      press(permissionTrigger());
      expect(document.querySelector("[data-asked-mode]")?.textContent).toBe(
        "Approval required from the next turn",
      );
      const checked = (name: string) =>
        screen.getByRole("menuitemradio", { name }).getAttribute("aria-checked");
      expect([checked("Full access"), checked("Approval required")]).toEqual(["true", "false"]);
      fireEvent.click(screen.getByRole("menuitemradio", { name: "Full access" }));
      expect(mock.actions.setThreadRuntimeMode).toHaveBeenCalledWith("th_turn", "full_access");

      const { active_turn_id: _over, ...rest } = after;
      const idle = { ...rest, agent_state: "done" as const };
      act(() => noteTurnMode("th_turn", idle));
      rerender(<ThreadControls summary={idle} />);
      expect(trigger()?.getAttribute("data-next")).toBeNull();
    });

    it("shows the turn's own mode after a reload, and the next turn's beside it", () => {
      const own = summary({
        thread_id: "th_said",
        harness: "codex",
        runtime_mode: "approval_required",
        turn_runtime_mode: "full_access",
        agent_state: "thinking",
        active_turn_id: "turn_1",
      });
      // The first thing this app hears of the thread.
      noteTurnMode("th_said", own);
      render(<ThreadControls summary={own} />);
      expect(trigger()?.textContent).toBe("Full access");
      expect(named()).toBe("Permissions: Full access · Approval required from the next turn");
    });

    it("goes when the computer refuses it, and when the thread said it first", async () => {
      const own = summary({ thread_id: "th_refused" });
      const { rerender } = render(<ThreadControls summary={own} />);
      const refuse = pick("Full access");
      expect(pendingMark()).not.toBeNull();
      await refuse(false);
      expect(named()).toBe("Permissions: Approval required");

      const take = pick("Plan");
      rerender(<ThreadControls summary={{ ...own, runtime_mode: "plan" }} />);
      expect(named()).toBe("Permissions: Plan");
      await take(true);
      rerender(<ThreadControls summary={own} />);
      expect(named()).toBe("Permissions: Approval required");
    });

    it("asks for the mode in force again when a person changes their mind", async () => {
      render(<ThreadControls summary={summary({ thread_id: "th_back" })} />);
      const first = pick("Full access");
      const second = pick("Approval required");
      expect(mock.actions.setThreadRuntimeMode.mock.calls).toEqual([
        ["th_back", "full_access"],
        ["th_back", "approval_required"],
      ]);
      expect(pendingMark()).toBeNull();
      // The older answer says nothing about the newer choice.
      await first(true);
      expect(pendingMark()).toBeNull();
      await second(true);
    });
  });

  it("opens the permission menu from the shortcut event", () => {
    render(<ThreadControls summary={summary()} />);
    act(() => {
      window.dispatchEvent(new CustomEvent("rein:permissions"));
    });
    expect(screen.getByRole("menuitemradio", { name: "Plan" })).toBeTruthy();
  });

  it("offers effort and fast only where the harness has them", () => {
    render(
      <ThreadControls
        summary={summary({ harness: "codex", reasoning_effort: "high", fast_available: true })}
      />,
    );
    expect(modelTrigger().textContent).toContain("High");
    openModelPanel();
    expect(level("High").getAttribute("aria-pressed")).toBe("true");
    expect(speedRow()).toBeTruthy();
    expect(fastOption()).toBeTruthy();
    cleanup();

    render(<ThreadControls summary={summary({ harness: "opencode" })} />);
    openModelPanel();
    expect(effortGroup()).toBeNull();
    expect(speedRow()).toBeNull();
  });

  it("sends a setting immediately on the confirmed model and serializes the next one", async () => {
    const effort = Promise.withResolvers<boolean>();
    mock.actions.setThreadReasoningEffort.mockReturnValueOnce(effort.promise);
    render(
      <ThreadControls
        summary={summary({ harness: "codex", model: "gpt-a", fast_available: true })}
      />,
    );
    const panel = openModelPanel();
    fireEvent.click(level("Low"));
    expect(mock.actions.setThreadReasoningEffort).toHaveBeenCalledWith("th_1", "low");
    expect(mock.actions.setThreadModel).not.toHaveBeenCalled();
    expect(panel.isConnected).toBe(true);
    fireEvent.click(fastOption());
    expect(mock.actions.setThreadFast).not.toHaveBeenCalled();
    expect(fastOption().getAttribute("aria-checked")).toBe("true");
    await act(async () => effort.resolve(true));
    expect(mock.actions.setThreadFast).toHaveBeenCalledWith("th_1", true);
  });

  const codex = summary({
    harness: "codex",
    model: "gpt-a",
    models: ["gpt-a", "gpt-b", "gpt-c"],
    fast_available: false,
    fast_models: { "gpt-b": false, "gpt-c": true },
    reasoning_effort: "low",
  });

  it("waits for both model replies before sending Fast and effort in order", async () => {
    const first = Promise.withResolvers<boolean>();
    const second = Promise.withResolvers<boolean>();
    const fast = Promise.withResolvers<boolean>();
    mock.actions.setThreadModel
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    mock.actions.setThreadFast.mockReturnValueOnce(fast.promise);
    const { rerender } = render(<ThreadControls summary={codex} />);
    openModelPanel();
    fireEvent.click(screen.getByRole("option", { name: /gpt-b/ }));
    fireEvent.click(screen.getByRole("option", { name: /gpt-c/ }));
    fireEvent.click(fastOption());
    fireEvent.click(level("High"));
    expect(mock.actions.setThreadModel.mock.calls).toEqual([["th_1", "gpt-b"]]);
    expect(mock.actions.setThreadFast).not.toHaveBeenCalled();
    expect(mock.actions.setThreadReasoningEffort).not.toHaveBeenCalled();
    expect(fastOption().getAttribute("aria-checked")).toBe("true");
    expect(level("High").getAttribute("aria-pressed")).toBe("true");

    await act(async () => first.resolve(true));
    expect(mock.actions.setThreadModel).toHaveBeenLastCalledWith("th_1", "gpt-c");
    rerender(<ThreadControls summary={{ ...codex, model: "gpt-b" }} />);
    expect(mock.actions.setThreadFast).not.toHaveBeenCalled();
    expect(mock.actions.setThreadReasoningEffort).not.toHaveBeenCalled();
    expect(fastOption().getAttribute("aria-checked")).toBe("true");
    await act(async () => second.resolve(true));
    expect(mock.actions.setThreadFast).toHaveBeenCalledWith("th_1", true);
    expect(mock.actions.setThreadReasoningEffort).not.toHaveBeenCalled();
    await act(async () => fast.resolve(true));
    expect(mock.actions.setThreadReasoningEffort).toHaveBeenCalledWith("th_1", "high");

    // An older summary must not undo either choice. Once caught up, later
    // changes from another client are visible again.
    const current = { ...codex, model: "gpt-c", fast_available: true };
    rerender(<ThreadControls summary={current} />);
    expect(fastOption().getAttribute("aria-checked")).toBe("true");
    expect(level("High").getAttribute("aria-pressed")).toBe("true");
    rerender(<ThreadControls summary={{ ...current, fast: true, reasoning_effort: "high" }} />);
    rerender(<ThreadControls summary={current} />);
    expect(fastOption().getAttribute("aria-checked")).toBe("false");
    expect(level("Low").getAttribute("aria-pressed")).toBe("true");
  });

  it("sends only the last queued level and rolls it back if refused", async () => {
    const pick = Promise.withResolvers<boolean>();
    mock.actions.setThreadModel.mockReturnValueOnce(pick.promise);
    mock.actions.setThreadReasoningEffort.mockResolvedValueOnce(false);
    const { rerender } = render(<ThreadControls summary={codex} />);
    openModelPanel();
    fireEvent.click(screen.getByRole("option", { name: /gpt-c/ }));
    fireEvent.click(level("Medium"));
    fireEvent.click(level("High"));
    rerender(<ThreadControls summary={{ ...codex, model: "gpt-c", fast_available: true }} />);
    expect(level("High").getAttribute("aria-pressed")).toBe("true");
    expect(mock.actions.setThreadReasoningEffort).not.toHaveBeenCalled();
    await act(async () => pick.resolve(true));
    expect(mock.actions.setThreadReasoningEffort.mock.calls).toEqual([["th_1", "high"]]);
    expect(level("Low").getAttribute("aria-pressed")).toBe("true");
  });

  it.each(["refused", "replaced"])(
    "drops both settings when the pending model is %s",
    async (outcome) => {
      const pick = Promise.withResolvers<boolean>();
      mock.actions.setThreadModel.mockReturnValueOnce(pick.promise);
      render(<ThreadControls summary={codex} />);
      openModelPanel();
      fireEvent.click(screen.getByRole("option", { name: /gpt-c/ }));
      fireEvent.click(level("High"));
      fireEvent.click(fastOption());
      if (outcome === "replaced") fireEvent.click(screen.getByRole("option", { name: /gpt-b/ }));
      await act(async () => pick.resolve(outcome === "replaced"));
      expect(mock.actions.setThreadFast).not.toHaveBeenCalled();
      expect(mock.actions.setThreadReasoningEffort).not.toHaveBeenCalled();
      expect(level("Low").getAttribute("aria-pressed")).toBe("true");
      expect(speedRow()).toBeNull();
      if (outcome === "replaced")
        expect(mock.actions.setThreadModel).toHaveBeenLastCalledWith("th_1", "gpt-b");
    },
  );

  it("hides the Fast row when the model's tier is unknown", () => {
    // Nothing has described this model (an older daemon, or a model this
    // thread never ran): the harness-wide answer must not offer the row.
    render(<ThreadControls summary={summary({ harness: "codex", model: "gpt-c" })} />);
    openModelPanel();
    expect(speedRow()).toBeNull();
  });

  it("drops the Fast row when a switch lands on a model without one", () => {
    const models = ["gpt-a", "gpt-b"];
    render(
      <ThreadControls
        summary={summary({ harness: "codex", model: "gpt-a", models, fast_available: true })}
      />,
    );
    openModelPanel();
    expect(fastOption()).toBeTruthy();
    cleanup();

    // The daemon reports the new model has no service tier: the row is gone.
    render(
      <ThreadControls
        summary={summary({ harness: "codex", model: "gpt-b", models, fast_available: false })}
      />,
    );
    openModelPanel();
    expect(speedRow()).toBeNull();
  });

  it("keeps a checked Fast row when the model has no tier, so it can be turned off", () => {
    render(
      <ThreadControls
        summary={summary({ harness: "codex", model: "gpt-b", fast: true, fast_available: false })}
      />,
    );
    openModelPanel();
    expect(screen.getByText("This model has no fast tier")).toBeTruthy();
    expect(fastOption().getAttribute("aria-checked")).toBe("true");
    fireEvent.click(screen.getByRole("radio", { name: "Standard" }));
    expect(mock.actions.setThreadFast).toHaveBeenCalledWith("th_1", false);
  });

  it("shows a note, not a mode row, for an agent whose modes are unknown", () => {
    mock.agents = [{ id: "demo", modes: [{ id: "code" }], models: [{ id: "m-1" }] }];
    render(
      <ThreadControls summary={summary({ harness: "acp", agent_id: "demo", model: "m-1" })} />,
    );
    press(permissionTrigger());
    // rein maps none of the agent's ids, so it offers no mode instead of
    // pretending the built-in four are available.
    expect(screen.queryByRole("group", { name: "Permission mode" })).toBeNull();
    expect(screen.getByText(/the agent manages its own mode/)).toBeTruthy();
  });

  it("offers an agent's probed levels only on its default model, before a session", () => {
    mock.agents = [{ id: "demo", modes: [], models: [{ id: "m-1" }], efforts: ["low", "high"] }];
    render(
      <ThreadControls summary={summary({ harness: "acp", agent_id: "demo", model: "default" })} />,
    );
    openModelPanel();
    // No "Default" level: only what the agent names.
    expect(levelsOffered()).toEqual(["Low", "High"]);
    cleanup();

    // The probe said nothing about a concrete model's levels.
    render(
      <ThreadControls summary={summary({ harness: "acp", agent_id: "demo", model: "m-1" })} />,
    );
    openModelPanel();
    expect(effortGroup()).toBeNull();
  });

  it("keeps showing a saved level, even one no longer offered", () => {
    mock.agents = [{ id: "demo", modes: [], models: [{ id: "m-1" }], efforts: [] }];
    render(
      <ThreadControls
        summary={summary({
          harness: "acp",
          agent_id: "demo",
          model: "m-1",
          reasoning_effort: "max",
          reasoning_efforts: [],
          reasoning_efforts_reported: true,
        })}
      />,
    );
    openModelPanel();
    // The saved level still shows, checked; there is no "Default" row.
    expect(levelsOffered()).toEqual(["Max"]);
    expect(level("Max").getAttribute("aria-pressed")).toBe("true");
  });

  it("trusts a live ACP session that reports no levels", () => {
    mock.agents = [{ id: "demo", modes: [], models: [{ id: "m-1" }], efforts: ["low", "high"] }];
    render(
      <ThreadControls
        summary={summary({
          harness: "acp",
          agent_id: "demo",
          model: "default",
          reasoning_efforts: [],
          reasoning_efforts_reported: true,
        })}
      />,
    );
    openModelPanel();
    expect(effortGroup()).toBeNull();
  });

  it("offers the agent's advertised modes and the live session's models", () => {
    mock.agents = [
      {
        id: "demo",
        modes: [{ id: "acceptEdits" }, { id: "bypassPermissions" }],
        models: [{ id: "m-1" }, { id: "m-2" }],
      },
    ];
    render(
      <ThreadControls
        summary={summary({ harness: "acp", agent_id: "demo", model: "m-1", models: ["m-3"] })}
      />,
    );
    press(permissionTrigger());
    const modes = screen.getAllByRole("menuitemradio").map((row) => row.getAttribute("aria-label"));
    expect(modes).toEqual(["Auto-accept edits", "Full access"]);
    act(() => {
      fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    });

    const panel = openModelPanel();
    // Before the host's harnesses are read, the rail holds the thread's own.
    expect(
      within(screen.getByRole("toolbar", { name: "Harnesses" }))
        .getAllByRole("button")
        .map((tab) => tab.getAttribute("aria-label")),
    ).toEqual(["Favorites", "ACP · demo"]);
    // The live session's catalogue wins over the probe's cached list.
    const listed = within(panel)
      .getAllByRole("option")
      .map((row) => row.textContent);
    expect(listed).toEqual([expect.stringContaining("m-1"), expect.stringContaining("m-3")]);
  });

  it("keeps a routed model in its group when the thread reports the choice", async () => {
    mock.proxyModels = [{ id: "routed-x" }];
    const { rerender } = render(<ThreadControls summary={summary()} />);
    openModelPanel();
    const row = screen.getByRole("option", { name: /routed-x/ });
    await act(async () => {
      fireEvent.click(row);
    });
    rerender(<ThreadControls summary={summary({ model: "routed-x" })} />);
    expect(screen.getByRole("option", { name: /routed-x/, selected: true })).toBe(row);
    expect(row.getAttribute("aria-checked")).toBe("true");
  });

  it("adds the routed models when proxy profiles load after the first render", async () => {
    render(<ThreadControls summary={summary()} />);
    const panel = openModelPanel();
    expect(within(panel).queryByText("Through CLIProxyAPI")).toBeNull();
    expect(within(panel).queryByRole("option", { name: /routed-late/ })).toBeNull();
    act(() => setProxyModels([{ id: "routed-late" }]));
    expect(within(panel).getByText("Through CLIProxyAPI")).toBeTruthy();
    expect(within(panel).getByRole("option", { name: /routed-late/ })).toBeTruthy();
  });

  it("shows the pending model and its controls immediately, then restores a refused choice", async () => {
    let answer!: (ok: boolean) => void;
    mock.actions.setThreadModel.mockReturnValueOnce(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    resetModelStoreForTests({
      loaded: true,
      catalogs: {
        codex: {
          harness: "codex",
          status: "ready",
          source: { kind: "harness" },
          models: [
            {
              id: "gpt-a",
              display_name: null,
              description: null,
              is_default: true,
              efforts: ["low"],
            },
            {
              id: "gpt-b",
              display_name: null,
              description: null,
              is_default: false,
              efforts: ["high"],
            },
          ],
          fetched_at: "2026-12-16T00:00:00Z",
          error: null,
          refreshing: false,
          revision: 1,
        },
      },
    });
    render(
      <ThreadControls
        summary={summary({
          harness: "codex",
          model: "gpt-a",
          fast_available: false,
          fast_models: { "gpt-b": true },
        })}
      />,
    );
    openModelPanel();
    const row = screen.getByRole("option", { name: /gpt-b/ });
    fireEvent.click(row);
    expect(row.getAttribute("aria-checked")).toBe("true");
    expect(levelsOffered()).toEqual(["High"]);
    expect(speedRow()).toBeTruthy();
    await act(async () => {
      answer(false);
    });
    expect(row.getAttribute("aria-checked")).toBe("false");
    expect(levelsOffered()).toEqual(["Low"]);
    expect(speedRow()).toBeNull();
  });

  it("keeps touch focus on a filtered custom id when the summary adds its regular row", async () => {
    const { rerender } = render(<ThreadControls summary={summary({ models: ["alias-long"] })} />);
    openModelPanel();
    const search = screen.getByRole("combobox");
    await waitFor(() => expect(document.activeElement).toBe(search));
    fireEvent.change(search, { target: { value: "alias" } });
    const custom = screen.getByRole("option", { name: /Use “alias”/ });
    fireEvent.pointerDown(custom, { pointerType: "touch" });
    await act(async () => {
      fireEvent(custom, new PointerEvent("click", { bubbles: true, pointerType: "touch" }));
    });
    expect(document.activeElement).toBe(custom);
    rerender(<ThreadControls summary={summary({ model: "alias", models: ["alias-long"] })} />);
    const selected = screen.getByRole("option", { name: /^alias(?!-)/ });
    await waitFor(() => expect(document.activeElement).toBe(selected));
    expect(selected.getAttribute("aria-checked")).toBe("true");
    expect(search.getAttribute("aria-activedescendant")).toBe(selected.id);
    expect(screen.getByDisplayValue("alias")).toBe(search);
  });

  it("switches to a listed model, or to an id typed into the search", async () => {
    const { rerender } = render(
      <ThreadControls
        summary={summary({ harness: "codex", model: "gpt-a", models: ["gpt-a", "gpt-b"] })}
      />,
    );
    openModelPanel();
    await act(async () => {
      fireEvent.click(screen.getByRole("option", { name: /gpt-b/ }));
    });
    expect(mock.actions.setThreadModel).toHaveBeenCalledWith("th_1", "gpt-b");
    rerender(
      <ThreadControls
        summary={summary({ harness: "codex", model: "gpt-b", models: ["gpt-a", "gpt-b"] })}
      />,
    );
    expect(screen.getByRole("option", { name: /gpt-b/, selected: true })).toBeTruthy();
    const search = screen.getByRole("combobox", { name: "Search Codex models" });
    fireEvent.change(search, { target: { value: "my-alias" } });
    fireEvent.click(screen.getByRole("option", { name: /Use “my-alias”/ }));
    expect(mock.actions.setThreadModel).toHaveBeenCalledWith("th_1", "my-alias");
  });

  it("shows placeholder rows while another provider's first list is read", async () => {
    resetModelStoreForTests();
    mock.loaded = true;
    mock.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "opencode", installed: "1.0.0" },
    ];
    render(<ThreadControls summary={summary()} />);
    openModelPanel();
    fireEvent.click(
      within(screen.getByRole("toolbar", { name: "Harnesses" })).getByRole("button", {
        name: "OpenCode",
      }),
    );
    const listbox = screen.getByRole("dialog");
    expect(listbox.querySelector('[aria-busy="true"] [data-slot="skeleton"]')).not.toBeNull();
    await waitFor(() =>
      expect(
        screen
          .getAllByRole("status")
          .some((node) => node.textContent === "Reading OpenCode models"),
      ).toBe(true),
    );
    expect(screen.queryByText(/Detecting/)).toBeNull();
  });

  it("lists every provider, and switches the thread after a confirmation", async () => {
    resetModelStoreForTests({ loaded: true });
    mock.loaded = true;
    mock.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "codex", installed: null },
      { harness: "opencode", installed: "1.0.0" },
      { harness: "antigravity", installed: null },
    ];
    mock.agents = [
      { id: "demo", name: "Demo", installed: true, modes: [], models: [{ id: "d-1" }] },
    ];
    mock.actions.switchThreadHarness.mockResolvedValueOnce({
      ok: true,
      dropped: [{ setting: "fast", value: "true" }],
    });
    const { rerender } = render(
      <ThreadControls summary={summary({ model: "claude-sonnet-5-5" })} />,
    );
    openModelPanel();
    const rail = within(screen.getByRole("toolbar", { name: "Harnesses" }));
    expect(rail.getAllByRole("button").map((tab) => tab.getAttribute("aria-label"))).toEqual([
      "Favorites",
      "Claude Code",
      "Codex",
      "OpenCode",
      "Antigravity",
      "ACP · Demo",
    ]);

    // A harness that is not installed is shown, but its models cannot be picked.
    fireEvent.click(rail.getByRole("button", { name: "Codex" }));
    // Said beside the list (and in the rail's tooltip).
    expect(screen.getAllByText("Codex isn’t installed on this host.").length).toBeGreaterThan(0);

    // Another provider's model asks first, then switches with that model.
    fireEvent.click(rail.getByRole("button", { name: "ACP · Demo" }));
    fireEvent.click(screen.getByRole("option", { name: /d-1/ }));
    expect(mock.actions.switchThreadHarness).not.toHaveBeenCalled();
    const confirm = await screen.findByRole("alertdialog");
    expect(confirm.textContent).toContain("Switch to ACP · Demo?");
    expect(confirm.textContent).toContain("handoff");
    fireEvent.click(within(confirm).getByRole("button", { name: "Switch" }));
    await waitFor(() =>
      expect(mock.actions.switchThreadHarness).toHaveBeenCalledWith("th_1", "acp", "d-1", "demo"),
    );
    // What the new provider dropped is said; the model itself is not changed in place.
    await waitFor(() =>
      expect(mock.actions.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Switched to ACP · Demo." }),
      ),
    );
    expect(mock.actions.setThreadModel).not.toHaveBeenCalled();
    rerender(
      <ThreadControls summary={summary({ harness: "acp", agent_id: "demo", model: "d-1" })} />,
    );
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(
      screen.getByRole("option", { name: /d-1/, selected: true }).hasAttribute("data-current"),
    ).toBe(true);
  });

  it("drops a confirmation when another thread comes into view, and never moves it", async () => {
    resetModelStoreForTests({ loaded: true });
    mock.loaded = true;
    mock.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "opencode", installed: "1.0.0" },
    ];
    // Thread B asks to switch to OpenCode...
    const { rerender } = render(<ThreadControls summary={summary({ thread_id: "th_b" })} />);
    openModelPanel();
    fireEvent.click(
      within(screen.getByRole("toolbar", { name: "Harnesses" })).getByRole("button", {
        name: "OpenCode",
      }),
    );
    fireEvent.change(screen.getByRole("combobox", { name: "Search OpenCode models" }), {
      target: { value: "a/b" },
    });
    fireEvent.click(screen.getByRole("option", { name: /Use “a\/b”/ }));
    await screen.findByRole("alertdialog");

    // ...then the reused composer shows thread A before it is confirmed.
    rerender(<ThreadControls summary={summary({ thread_id: "th_a" })} />);
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(mock.actions.switchThreadHarness).not.toHaveBeenCalled();

    // Back on B, nothing is waiting either: the choice was dismissed.
    rerender(<ThreadControls summary={summary({ thread_id: "th_b" })} />);
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(mock.actions.switchThreadHarness).not.toHaveBeenCalled();
  });

  it("switches the thread whose picker asked", async () => {
    resetModelStoreForTests({ loaded: true });
    mock.loaded = true;
    mock.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "opencode", installed: "1.0.0" },
    ];
    render(<ThreadControls summary={summary({ thread_id: "th_b" })} />);
    openModelPanel();
    fireEvent.click(
      within(screen.getByRole("toolbar", { name: "Harnesses" })).getByRole("button", {
        name: "OpenCode",
      }),
    );
    fireEvent.change(screen.getByRole("combobox", { name: "Search OpenCode models" }), {
      target: { value: "a/b" },
    });
    fireEvent.click(screen.getByRole("option", { name: /Use “a\/b”/ }));
    const confirm = await screen.findByRole("alertdialog");
    fireEvent.click(within(confirm).getByRole("button", { name: "Switch" }));
    await waitFor(() =>
      expect(mock.actions.switchThreadHarness).toHaveBeenCalledWith(
        "th_b",
        "opencode",
        "a/b",
        null,
      ),
    );
  });

  it("does not switch when the confirmation is cancelled, or while a turn runs", async () => {
    resetModelStoreForTests({ loaded: true });
    mock.loaded = true;
    mock.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "opencode", installed: "1.0.0" },
    ];
    render(<ThreadControls summary={summary({ models: [] })} />);
    openModelPanel();
    const rail = within(screen.getByRole("toolbar", { name: "Harnesses" }));
    fireEvent.click(rail.getByRole("button", { name: "OpenCode" }));
    const search = screen.getByRole("combobox", { name: "Search OpenCode models" });
    fireEvent.change(search, { target: { value: "a/b" } });
    fireEvent.click(screen.getByRole("option", { name: /Use “a\/b”/ }));
    const confirm = await screen.findByRole("alertdialog");
    fireEvent.click(within(confirm).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(mock.actions.switchThreadHarness).not.toHaveBeenCalled();
    cleanup();

    render(<ThreadControls summary={summary({ active_turn_id: "turn_1" })} />);
    openModelPanel();
    fireEvent.click(
      within(screen.getByRole("toolbar", { name: "Harnesses" })).getByRole("button", {
        name: "OpenCode",
      }),
    );
    expect(
      screen.getAllByText("Switch providers once the turn ends and nothing is queued.").length,
    ).toBeGreaterThan(0);
  });

  it("moves the thread to an agent that names no models, on the model it picks", async () => {
    // Its list was read successfully and is empty.
    resetModelStoreForTests({
      catalogs: {
        "acp:solo": {
          harness: "acp",
          agent_id: "solo",
          status: "ready",
          models: [],
          source: { kind: "harness" },
          fetched_at: "2026-11-28T00:00:00.000Z",
          error: null,
          refreshing: false,
          revision: 1,
        },
      },
      loaded: true,
    });
    mock.loaded = true;
    mock.rows = [{ harness: "claude_code", installed: "2.1.329" }];
    mock.agents = [{ id: "solo", name: "Solo", installed: true, modes: [], models: [] }];
    render(<ThreadControls summary={summary()} />);
    openModelPanel();
    fireEvent.click(
      within(screen.getByRole("toolbar", { name: "Harnesses" })).getByRole("button", {
        name: "ACP · Solo",
      }),
    );
    expect(screen.queryAllByRole("option")).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Use ACP · Solo" }));
    const confirm = await screen.findByRole("alertdialog");
    expect(confirm.textContent).toContain("the model it picks");
    fireEvent.click(within(confirm).getByRole("button", { name: "Switch" }));
    // No model is named: the agent runs on its own pick.
    await waitFor(() =>
      expect(mock.actions.switchThreadHarness).toHaveBeenCalledWith(
        "th_1",
        "acp",
        "default",
        "solo",
      ),
    );
  });

  it("shows the model a session reported, and compares picks with the selection", () => {
    mock.agents = [{ id: "demo", modes: [], models: [{ id: "m-1" }, { id: "m-2" }] }];
    render(
      <ThreadControls
        summary={summary({
          harness: "acp",
          agent_id: "demo",
          model: "default",
          reported_model: "m-2",
          models: ["m-1", "m-2"],
        })}
      />,
    );
    // The label is what runs; the selection stays the agent's default.
    expect(modelTrigger().textContent).toContain("m-2");
    openModelPanel();
    // Picking the model it runs is a real selection, so it is sent.
    fireEvent.click(screen.getByRole("option", { name: /m-2/ }));
    expect(mock.actions.setThreadModel).toHaveBeenCalledWith("th_1", "m-2");
  });

  it("shows a thread on such an agent as the agent's pick, not as default", () => {
    mock.agents = [{ id: "solo", name: "Solo", installed: true, modes: [], models: [] }];
    render(
      <ThreadControls summary={summary({ harness: "acp", agent_id: "solo", model: "default" })} />,
    );
    expect(modelTrigger().textContent).toContain("Agent picks the model");
    expect(modelTrigger().textContent).not.toContain("default");
  });
});
