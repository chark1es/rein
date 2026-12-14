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

const toasts: Array<{ title: string; description?: string; action?: { label: string } }> = [];
const dismissed: unknown[] = [];
vi.mock("@/lib/toast", () => ({
  pushToast: (toast: { title: string; description?: string; action?: { label: string } }) => {
    toasts.push(toast);
    return `toast_${toasts.length}`;
  },
  dismissToast: (id: unknown) => {
    dismissed.push(id);
  },
}));

let connection = "online";

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    getClient: () => client,
    useApp: <T,>(selector: (state: unknown) => T) =>
      selector({
        connection: { status: connection },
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
  dismissed.length = 0;
  connection = "online";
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

  it("finds a rein.json added after the thread first looked, on activation and on reconnect", async () => {
    const { trust: _trust, config: _config, hash: _hash, ...rest } = file();
    view = { ...rest, present: false };
    const reads = () => requests.filter((r) => r.type === "get_project_config").length;
    const { rerender } = render(<ProjectActionsMenu summary={summary} />);
    await waitFor(() => expect(reads()).toBe(1));
    expect(screen.queryByRole("button", { name: "Project actions" })).toBeNull();

    // The file is added; the person comes back to this thread from another
    // one in the same folder.
    view = file();
    const other = { ...summary, thread_id: "thread_2" } as ThreadSummary;
    rerender(<ProjectActionsMenu summary={other} />);
    expect(await screen.findByRole("button", { name: "Project actions" })).toBeTruthy();
    expect(reads()).toBe(2);

    // The file changes while this device is offline; the reconnect reads it.
    view = {
      ...file(),
      hash: "def456",
      config: {
        actions: [
          {
            name: "Lint",
            command: "cargo clippy",
            icon: "lint",
            run_on_worktree_create: false,
            run_on_settle: false,
            stop_on_settle: false,
          },
        ],
      },
    };
    connection = "offline";
    rerender(<ProjectActionsMenu summary={other} />);
    connection = "online";
    rerender(<ProjectActionsMenu summary={other} />);
    await waitFor(() => expect(reads()).toBe(3));
    fireEvent.click(await screen.findByRole("button", { name: "Project actions" }));
    expect(await screen.findByRole("menuitem", { name: /^Lint/ })).toBeTruthy();
  });

  it("says once that one unapproved file's commands were skipped across threads", () => {
    setFrameFront(null);
    const skip = (runId: string, threadId: string, action: string): ProjectActionRun => ({
      run_id: runId,
      host: "host_1",
      thread_id: threadId,
      action,
      command: "cargo clean",
      trigger: "settle",
      cwd: `/worktrees/${threadId}`,
      started_at: "2026-01-01T00:00:00Z",
      skipped: "untrusted",
      project_path: "/work",
      config_hash: "abc123",
    });
    act(() => {
      emitProjectActionFrame(client, { run: skip("s1", "thread_1", "Clean") });
      emitProjectActionFrame(client, { run: skip("s2", "thread_1", "Stop") });
      emitProjectActionFrame(client, { run: skip("s3", "thread_2", "Clean") });
    });
    // Each new skip replaces the toast before it: one stays on screen.
    expect(toasts).toHaveLength(3);
    expect(dismissed).toEqual(["toast_1", "toast_2"]);
    expect(toasts[2]?.title).toBe("3 commands from rein.json didn't run: it isn't approved");
    expect(toasts[2]?.description).toBe("In 2 threads");
    expect(toasts[2]?.action?.label).toBe("Review");

    // Another content of the file is another thing to say.
    act(() => {
      emitProjectActionFrame(client, {
        run: { ...skip("s4", "thread_3", "Clean"), config_hash: "zzz" },
      });
    });
    expect(dismissed).toHaveLength(2);
    expect(toasts[3]?.title).toBe("Clean didn't run on settle: rein.json isn't approved");
  });
});
