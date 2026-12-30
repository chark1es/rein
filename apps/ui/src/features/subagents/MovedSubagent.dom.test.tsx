// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import type { SubagentView, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { createThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { landingOf, type SubagentLanding } from "./MovedSubagent";
import { SubagentsPanel } from "./SubagentsPanel";
import { subagentStore } from "./subagentStore";

await ensureNamespaces(["thread"]);

const initial = getState();
const initialSubagents = subagentStore.getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  subagentStore.setState(initialSubagents);
});

const thread = {
  thread_id: "thr_moved",
  host: "host_studio",
  harness: "claude_code",
  title: "Ship the release",
  workspace_path: "/home/you/api",
  agent_state: "done",
  active_turn_id: null,
  waits: [],
} as unknown as ThreadSummary;

function finished(landing?: SubagentLanding): SubagentView {
  const at = new Date(Date.now() - 60_000).toISOString();
  return {
    subagent_id: "sa_moved_0_thr_moved",
    parent_thread_id: thread.thread_id,
    child_thread_id: "thr_child",
    task: "Fix the parser",
    harness: "codex",
    host: "host_laptop",
    model: "gpt-5",
    isolation: "worktree",
    workspace_path: "",
    branch: "rein/sa-1",
    depth: 1,
    state: "completed",
    agent_state: "done",
    progress: { turns_started: 1, turns_completed: 1, tokens: 10, elapsed_ms: 5, current: null },
    budget: { max_turns: null, max_wall_time_secs: null, max_tokens: null },
    context: { kind: "none" },
    credential: { label: "", shared_with_parent: false },
    created_at: at,
    started_at: at,
    finished_at: at,
    result: { text: "The parser is fixed.", files_changed: [], error: null, landing },
    remote: { machine_id: "m_laptop", machine_name: "Laptop", reachable: false, last_seen: null },
  } as unknown as SubagentView;
}

function show(view: SubagentView) {
  const log = createThreadLog();
  log.loaded = true;
  store.setState({
    ...getState(),
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
  subagentStore.setState({
    ...subagentStore.getState(),
    byThread: {
      [thread.thread_id]: {
        views: { [view.subagent_id]: view },
        loading: false,
        loaded: true,
        error: null,
      },
    },
  });
  return render(<SubagentsPanel thread={thread} />);
}

describe("a subagent that came with a moved thread", () => {
  it("shows its report and where its branch is, and takes no follow-up", () => {
    const { container } = show(
      finished({ state: "left_behind", commit: "a".repeat(40), computer: "Laptop" }),
    );
    const moved = container.querySelector("[data-subagent-moved='left_behind']");
    expect(moved?.textContent).toContain("The parser is fixed.");
    expect(moved?.textContent).toContain("Only on Laptop, not in this thread’s branch");
    expect(moved?.textContent).toContain("rein/sa-1 @ aaaaaaaaaaaa");
    expect(container.querySelector("[data-subagent-follow-up]")).toBeNull();
  });

  it("names the remote branch that holds the work", () => {
    const { container } = show(
      finished({ state: "pushed", remote_ref: "origin/fix", computer: "Laptop" }),
    );
    expect(container.textContent).toContain("pushed to origin/fix");
  });

  it("leaves a subagent of this thread as it was", () => {
    const view = finished();
    expect(landingOf(view)).toBeNull();
    const { container } = show(view);
    expect(container.querySelector("[data-subagent-moved]")).toBeNull();
    expect(container.querySelector("[data-subagent-follow-up]")).not.toBeNull();
  });
});
