// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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
  };
  return { state, subagents, closeDelegate: vi.fn(), spawnSubagent: vi.fn() };
});

vi.mock("@/lib/store/appStore", () => ({
  onClientChange: () => () => undefined,
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
}));

vi.mock("./subagentStore", () => ({
  useSubagentStore: (selector: (state: unknown) => unknown) => selector(mock.subagents),
  closeDelegate: mock.closeDelegate,
  spawnSubagent: mock.spawnSubagent,
}));

import { DelegateDialog } from "./DelegateDialog";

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
    usage: {},
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    unread: false,
    ...overrides,
  } as ThreadSummary;
}

describe("DelegateDialog draft", () => {
  beforeEach(() => {
    cleanup();
    for (const key of Object.keys(mock.state)) delete mock.state[key];
    mock.state.hosts = {
      host_a: { host_id: "host_a", name: "atlas", online: true, harnesses: ["claude_code"] },
    };
    mock.spawnSubagent.mockReset();
    mock.subagents.delegateOpen = true;
    mock.subagents.spawning = false;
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
    mock.spawnSubagent.mockResolvedValue(true);
    render(<DelegateDialog thread={thread()} />);
    fireEvent.change(screen.getByLabelText("Task"), { target: { value: "Run the benchmarks" } });
    const picker = await waitFor(() => screen.getByRole("combobox", { name: /Host/ }));
    fireEvent.pointerDown(picker, { button: 0, ctrlKey: false, pointerType: "mouse" });
    const nas = await screen.findByRole("option", { name: /NAS/ });
    expect(nas.getAttribute("aria-disabled") ?? nas.getAttribute("data-disabled")).not.toBeNull();
    fireEvent.click(await screen.findByRole("option", { name: /Studio/ }));
    fireEvent.change(await screen.findByLabelText("Project on Studio"), {
      target: { value: "api" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
    await waitFor(() => expect(mock.spawnSubagent).toHaveBeenCalled());
    expect(mock.spawnSubagent.mock.calls[0]?.[0]).toMatchObject({
      host: "host_studio",
      workspace: "api",
      harness: "claude_code",
    });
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
          usage: { input_tokens: 120 },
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
