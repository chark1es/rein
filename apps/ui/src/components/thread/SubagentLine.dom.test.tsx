// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { subagentStore } from "@/features/subagents/subagentStore";
import type { SubagentView } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { DelegatedItem } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { DelegatedLine } from "./SubagentLine";

const request = vi.hoisted(() => vi.fn());
const client = vi.hoisted(() => ({ request, onDevicesChanged: () => () => undefined }));
vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return { ...actual, getClient: () => client };
});

await ensureNamespaces(["thread"]);

const initial = subagentStore.getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  subagentStore.setState(initial);
  request.mockReset();
});

const started = new Date(Date.now() - 95_000).toISOString();

function view(): SubagentView {
  return {
    subagent_id: "sa_1",
    parent_thread_id: "thr_parent",
    child_thread_id: "thr_child",
    task: "Port the parser",
    harness: "codex",
    host: "host_laptop",
    model: "gpt-test",
    isolation: "shared",
    workspace_path: "/home/you/api",
    branch: null,
    depth: 1,
    state: "running",
    agent_state: "thinking",
    progress: {
      turns_started: 1,
      turns_completed: 0,
      tokens: 1_200,
      elapsed_ms: 95_000,
      current: "reading the grammar",
    },
    budget: { max_turns: null, max_wall_time_secs: null, max_tokens: null },
    context: { kind: "none" },
    credential: { label: "this computer's sign-in", shared_with_parent: true },
    created_at: started,
    started_at: started,
    finished_at: null,
    result: null,
    remote: null,
    nested: null,
  } as unknown as SubagentView;
}

const item: DelegatedItem = {
  kind: "delegated",
  itemId: "item_delegated_1",
  subagentId: "sa_1",
  threadId: "thr_child",
  task: "Port the parser",
  harness: "codex",
  host: "host_laptop",
  model: "gpt-test",
  state: "running",
  agentState: "thinking",
};

describe("a rein delegation's line in the conversation", () => {
  it("shows the same elapsed time and hover card as its row in the Subagents tab", async () => {
    subagentStore.setState({
      ...initial,
      byThread: {
        thr_parent: {
          views: { sa_1: view() },
          loading: false,
          loaded: true,
          error: null,
        },
      },
    });
    render(<DelegatedLine item={item} threadId="thr_parent" />);
    const line = document.querySelector('[data-subagent-line="sa:sa_1"]');
    // The row's clock: started 95 s ago.
    expect(line?.textContent).toMatch(/1:3\d/);
    // The hover card's code loads with the first line that shows one; a
    // loaded test run can take a while to bring it in.
    const label = await waitFor(
      () => {
        const trigger = line?.querySelector("span.t[aria-describedby]");
        if (!trigger) throw new Error("no hover card yet");
        return trigger;
      },
      { timeout: 3_000 },
    );
    await act(async () => {
      fireEvent.pointerEnter(label, { pointerType: "mouse" });
      fireEvent.pointerMove(label, { pointerType: "mouse" });
    });
    await waitFor(
      () => {
        const card = screen.getByRole("tooltip", { hidden: true });
        expect(card.hasAttribute("data-open")).toBe(true);
        expect(card.textContent).toContain("reading the grammar");
      },
      { timeout: 3_000 },
    );
  });

  it("asks for the thread's subagents when they are not loaded yet", async () => {
    request.mockResolvedValue({ type: "subagents", subagents: [view()] });
    render(<DelegatedLine item={item} threadId="thr_parent" />);
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith(
        expect.objectContaining({
          type: "subagent",
          request: expect.objectContaining({ type: "list_subagents", parent_thread: "thr_parent" }),
        }),
      ),
    );
    await waitFor(() =>
      expect(document.querySelector('[data-subagent-line="sa:sa_1"]')?.textContent).toMatch(
        /1:3\d/,
      ),
    );
  });
});
