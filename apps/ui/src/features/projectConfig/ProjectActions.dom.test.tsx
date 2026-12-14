// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { ProjectActionRun, ProjectConfigView, ThreadSummary } from "@/gen";
import { installPopupStubs } from "@/test/popups";

const requests: Array<{ type: string } & Record<string, unknown>> = [];
let view: ProjectConfigView;

const client = {
  projectConfig: true,
  request: vi.fn(async (body: { type: string } & Record<string, unknown>) => {
    requests.push(body);
    switch (body.type) {
      case "get_project_config":
        return { type: "project_config", view };
      case "set_project_config_trust":
        // The daemon approves only the content the person was shown.
        if (body.hash !== view.hash) throw new Error("changed");
        view = { ...view, trust: "trusted" };
        return { type: "project_config", view };
      case "list_project_action_runs":
        return { type: "project_action_runs", runs: [] };
      case "run_project_action":
        return {
          type: "project_action_run",
          run: {
            run_id: "run_1",
            host: "host_1",
            thread_id: "thread_1",
            action: body.action,
            command: "cargo test",
            trigger: "manual",
            cwd: "/work",
            terminal_id: "term_1",
            started_at: "2026-01-01T00:00:00Z",
          },
        };
      default:
        throw new Error(`unexpected ${body.type}`);
    }
  }),
};

const toasts: Array<{ title: string; action?: { label: string } }> = [];
vi.mock("@/lib/toast", () => ({
  pushToast: (toast: { title: string; action?: { label: string } }) => {
    toasts.push(toast);
    return "toast";
  },
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    getClient: () => client,
    useApp: <T,>(selector: (state: unknown) => T) =>
      selector({
        connection: { status: "online" },
        hosts: { host_1: { name: "atlas" } },
        ui: { selectedThreadId: "thread_1" },
        threads: {},
      }),
    getState: () => ({ ui: { selectedThreadId: "thread_1" }, threads: {} }),
    openThread: vi.fn(),
    setLayout: vi.fn(),
  };
});

import { emitProjectActionFrame, setFrameFront } from "@/lib/client/frames";
import { hasQueuedTerminal, resetTerminalAttachesForTests } from "../terminal/attachQueue";
import { ProjectActionsMenu } from "./ProjectActionsMenu";
import { ProjectConfigReviewDialog } from "./ReviewDialog";
import { resetProjectConfigForTests } from "./store";

const summary = {
  thread_id: "thread_1",
  host: "host_1",
  workspace_path: "/work",
  chat: false,
  title: "Fix the parser",
} as unknown as ThreadSummary;

function file(): ProjectConfigView {
  return {
    host: "host_1",
    path: "/work",
    project_path: "/work",
    config_path: "/work/rein.json",
    present: true,
    hash: "abc123",
    config: {
      actions: [
        {
          name: "Test",
          command: "cargo test",
          icon: "test",
          run_on_worktree_create: false,
          run_on_settle: true,
          stop_on_settle: false,
        },
      ],
    },
    warnings: [],
    trust: "untrusted",
    overrides: {},
    defaults: {},
    resolved: {
      base_branch_source: "default",
      submodules: "recursive",
      submodules_source: "default",
    },
  };
}

beforeAll(() => installPopupStubs());

beforeEach(() => {
  view = file();
  requests.length = 0;
  toasts.length = 0;
  resetProjectConfigForTests();
  resetTerminalAttachesForTests();
});

afterEach(cleanup);

describe("project actions", () => {
  it("is hidden when the thread's folder has no rein.json", async () => {
    const { trust: _trust, config: _config, hash: _hash, ...rest } = file();
    view = { ...rest, present: false };
    render(<ProjectActionsMenu summary={summary} />);
    await waitFor(() => expect(requests.some((r) => r.type === "get_project_config")).toBe(true));
    expect(screen.queryByRole("button", { name: "Project actions" })).toBeNull();
  });

  it("asks for approval of the exact content before an action runs, then runs it", async () => {
    render(
      <>
        <ProjectActionsMenu summary={summary} />
        <ProjectConfigReviewDialog />
      </>,
    );
    const trigger = await screen.findByRole("button", { name: "Project actions" });
    fireEvent.click(trigger);
    expect(await screen.findByText("Not approved on this computer")).toBeTruthy();
    fireEvent.click(await screen.findByRole("menuitem", { name: /^Test/ }));

    // Not approved: the review opens, and nothing ran.
    expect(await screen.findByRole("dialog", { name: "Review rein.json" })).toBeTruthy();
    expect(requests.some((r) => r.type === "run_project_action")).toBe(false);
    expect(screen.getByText("Runs when the thread settles")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Approve and run Test" }));

    await waitFor(() =>
      expect(requests.find((r) => r.type === "set_project_config_trust")?.hash).toBe("abc123"),
    );
    await waitFor(() => {
      const run = requests.find((r) => r.type === "run_project_action");
      expect(run).toMatchObject({ action: "Test", hash: "abc123", thread_id: "thread_1" });
    });
    // Its output opens in the thread's terminal panel.
    await waitFor(() => expect(hasQueuedTerminal("thread_1")).toBe(true));
  });

  it("names a failed automatic run once, with a way to its output", () => {
    // The fake client stands in for the computer in front.
    setFrameFront(null);
    const run: ProjectActionRun = {
      run_id: "run_9",
      host: "host_1",
      thread_id: "thread_1",
      action: "Clean",
      command: "cargo clean",
      trigger: "settle",
      cwd: "/work",
      terminal_id: "term_9",
      started_at: "2026-01-01T00:00:00Z",
    };
    act(() => {
      emitProjectActionFrame(client, { run });
      emitProjectActionFrame(client, {
        run: { ...run, exit: { status: 2, signal: null, at: "2026-01-01T00:01:00Z" } },
      });
      emitProjectActionFrame(client, {
        run: { ...run, exit: { status: 2, signal: null, at: "2026-01-01T00:01:00Z" } },
      });
    });
    expect(toasts).toHaveLength(1);
    expect(toasts[0]?.title).toBe("Clean failed with exit status 2");
    expect(toasts[0]?.action?.label).toBe("Show output");

    act(() => {
      const { terminal_id: _none, ...noTerminal } = run;
      emitProjectActionFrame(client, {
        run: {
          ...noTerminal,
          run_id: "run_10",
          trigger: "worktree_create",
          skipped: "untrusted",
        },
      });
    });
    expect(toasts[1]?.action?.label).toBe("Review");
  });
});
