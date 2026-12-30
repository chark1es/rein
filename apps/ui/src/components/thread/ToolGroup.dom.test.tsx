// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary, ToolCall } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn, TurnItem } from "@/lib/store/projection";
import { setToolCallMode } from "@/lib/toolCallMode";
import { resetOpenRows } from "./ToolCard";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide", "thread"]);

const summary: ThreadSummary = {
  thread_id: "thread_1",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Fix the parser",
  workspace_path: "/work",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  reasoning_efforts: [],
  reasoning_efforts_reported: false,
  models: [],
  fast: false,
  tab: "done",
  placed_by_user: false,
  pinned: false,
  snoozed_until: null,
  last_activity: "2026-01-01T00:00:00Z",
  agent_state: "done",
  usage: {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cost_micros: 0,
    duration_ms: 0,
    generation_ms: 0,
    tps: 0,
  },
  needs_attention: false,
  pending_guest_requests: 0,
  unread: false,
  queued_count: 0,
  queue_revision: 0,
  steer: false,
  resume_at: null,
  limit: null,
  ttft_ms: null,
  context_window: null,
  context_fill_percent: null,
  rewind: "handoff",
  file_rewind: false,
};

function call(id: string, name: string, extra: Partial<ToolCall> = {}): TurnItem {
  return {
    kind: "tool",
    itemId: id,
    toolCall: {
      tool_call_id: id,
      name,
      status: "completed",
      summary: `${name} target`,
      input: { path: `/work/${id}.ts` },
      output: `output of ${id}`,
      started_at: "2026-01-01T00:00:00Z",
      completed_at: "2026-01-01T00:00:00.200Z",
      ...extra,
    },
  };
}

function say(id: string, text: string): TurnItem {
  return {
    kind: "message",
    itemId: id,
    role: "assistant",
    text,
    attachments: [],
    streaming: false,
  };
}

function turn(items: TurnItem[]): StreamTurn {
  return {
    id: "turn_1",
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items,
    usage: null,
    changes: null,
  };
}

function block(value: StreamTurn, threadId = "thread_1") {
  return (
    <TurnBlock
      turn={value}
      turns={[value]}
      threadId={threadId}
      {...turnSummaryProps(summary)}
      onReply={() => {}}
    />
  );
}

function show(value: StreamTurn, threadId = "thread_1") {
  return render(block(value, threadId));
}

afterEach(() => {
  cleanup();
  resetOpenRows();
  setToolCallMode("all");
});

describe("tool calls in a turn", () => {
  it("folds a run of calls under one line, closed until opened", () => {
    show(
      turn([
        say("m1", "Looking around."),
        call("t1", "Read"),
        call("t2", "Read"),
        call("t3", "Bash", { status: "failed" }),
        say("m2", "Found it."),
      ]),
    );

    // The visible summary is the fold's name, so a screen reader hears what
    // ran and what failed without opening it.
    const fold = screen.getByRole("button", { name: /3 tool calls.*Read 2 · Bash.*1 failed/ });
    expect(fold.getAttribute("aria-expanded")).toBe("false");
    expect(fold.textContent).toContain("3 tool calls");
    expect(fold.textContent).toContain("Read 2 · Bash");
    expect(fold.textContent).toContain("1 failed");
    expect(screen.queryByRole("button", { name: /Read target/ })).toBeNull();

    fireEvent.click(fold);
    expect(fold.getAttribute("aria-expanded")).toBe("true");
    // Each call is named by what it did, and opens in place.
    const reads = screen.getAllByRole("button", { name: /Read target/ });
    expect(reads).toHaveLength(2);
    expect(reads[0]?.getAttribute("aria-expanded")).toBe("false");
    expect(reads[0]?.hasAttribute("aria-haspopup")).toBe(false);
  });

  it("keeps each run between the messages it came between", () => {
    const { container } = show(
      turn([say("m1", "First."), call("t1", "Read"), say("m2", "Second."), call("t2", "Edit")]),
    );
    const order = [...container.querySelectorAll(".stream-prose, .q-tools")].map((node) =>
      node.classList.contains("q-tools") ? "tools" : node.textContent,
    );
    expect(order).toEqual(["First.", "tools", "Second.", "tools"]);
  });

  it("keeps one fold across a blank line the harness sent between calls", () => {
    const { container } = show(
      turn([call("t1", "Read"), say("m1", "\n\n"), call("t2", "Read"), say("m2", "Done.")]),
    );
    expect(container.querySelectorAll(".q-tools")).toHaveLength(1);
    expect(screen.getByRole("button", { name: /^2 tool calls/ })).toBeTruthy();
  });

  it("opens a call's input and output in place, under its row", () => {
    show(turn([call("t1", "Grep")]));

    const row = screen.getByRole("button", { name: /Grep target/ });
    fireEvent.click(row);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(row.getAttribute("aria-expanded")).toBe("true");
    const detail = screen.getByRole("region", { name: /Grep target/ });
    expect(row.getAttribute("aria-controls")).toBe(detail.id);
    // Each field is a name and its value, never the input's raw JSON.
    expect(within(detail).getByText("path")).toBeTruthy();
    expect(within(detail).getByText("/work/t1.ts")).toBeTruthy();
    expect(detail.textContent).not.toContain("{");
    expect(detail.textContent).toContain("output of t1");

    fireEvent.click(row);
    expect(row.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("region")).toBeNull();
  });

  it("shows a command's output as a terminal leaves it, and copies its plain text", () => {
    const writeText = vi.fn(async (_text: string) => undefined);
    vi.stubGlobal(
      "navigator",
      Object.assign(Object.create(navigator), { clipboard: { writeText } }),
    );
    try {
      const output = "10%\r100%\n\x1b[32m✓\x1b[39m passed";
      const { container } = show(turn([call("t1", "Bash", { output })]));
      fireEvent.click(screen.getByRole("button", { name: /Bash target/ }));
      expect(container.querySelector(".q-tool-io-out")?.textContent).toBe("100%\n✓ passed");
      expect(container.querySelector(".q-ansi-green")?.textContent).toBe("✓");
      fireEvent.click(screen.getByRole("button", { name: "Copy" }));
      expect(writeText).toHaveBeenCalledWith("100%\n✓ passed");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("names a tool in words and never shows raw JSON on its row", () => {
    show(
      turn([
        call("t1", "ScheduleWakeup", {
          // A call recorded before the daemon summarised unknown tools.
          summary: '{"delaySeconds":1200,"noop":true,"prompt":"Check CI for the PR"}',
          input: { delaySeconds: 1200, noop: true, prompt: "Check CI for the PR" },
        }),
        say("m1", "Waiting."),
        call("t2", "mcp__github__create_issue", {
          summary: "Flaky auth test",
          input: { title: "Flaky auth test" },
        }),
      ]),
    );

    const wakeup = screen.getByRole("button", { name: /Schedule wakeup/ });
    expect(wakeup.querySelector(".verb")?.textContent).toBe("Schedule wakeup");
    expect(wakeup.querySelector(".tgt")?.textContent).toBe("Check CI for the PR");
    expect(wakeup.textContent).not.toContain("{");

    const mcp = screen.getByRole("button", { name: /Create issue/ });
    expect(mcp.querySelector(".verb")?.textContent).toBe("Create issue");
    // The exact name, with its server, is in the details.
    fireEvent.click(mcp);
    expect(screen.getByRole("region").textContent).toContain("mcp__github__create_issue");
  });

  it("marks a running call without the agent's orb", () => {
    const { container } = show(
      turn([call("t1", "Bash", { status: "running", completed_at: null, output: null })]),
    );
    const row = screen.getByRole("button", { name: /Bash target/ });
    expect(row.hasAttribute("data-running")).toBe(true);
    // The orb belongs to the agent's live line; a tool row has a still icon.
    expect(row.querySelector("canvas")).toBeNull();
    expect(row.querySelector(".st svg")).toBeTruthy();
    expect(row.textContent).toContain("running");
    fireEvent.click(row);
    expect(container.querySelector(".q-tool-io-none")?.textContent).toBe("No output yet.");
  });

  it("leaves only the agent's words when tool calls are hidden", () => {
    setToolCallMode("hide-all");
    const { container } = show(
      turn([say("m1", "First."), call("t1", "Read"), call("t2", "Bash"), say("m2", "Second.")]),
    );
    expect(container.querySelector(".q-tools")).toBeNull();
    expect(container.textContent).toContain("First.");
    expect(container.textContent).toContain("Second.");
  });

  it("says a call failed even when it took a while or changed lines", () => {
    show(
      turn([
        call("t1", "Bash", {
          status: "failed",
          started_at: "2026-01-01T00:00:00Z",
          completed_at: "2026-01-01T00:00:02Z",
        }),
        say("m1", "Next."),
        call("t2", "Edit", { status: "failed", stats: { kind: "diff", added: 1, removed: 4 } }),
        say("m2", "And."),
        call("t3", "Write", { status: "denied" }),
      ]),
    );
    const slow = screen.getByRole("button", { name: /Bash target/ });
    expect(slow.querySelector(".m")?.textContent).toBe("failed · 2 sec");
    const edited = screen.getByRole("button", { name: /Edit target/ });
    expect(edited.querySelector(".m")?.textContent).toBe("failed · +1 −4");
    const denied = screen.getByRole("button", { name: /Write target/ });
    expect(denied.querySelector(".m")?.textContent).toBe("denied");
    // Quiet, as in T3: the row is marked failed for its faint icon tint, but
    // nothing on it takes the loud danger colour of a real error.
    for (const row of [slow, edited, denied]) {
      expect(row.hasAttribute("data-failed")).toBe(true);
      expect(row.querySelector(".q-danger")).toBeNull();
    }
    // A finished call that went well shows only what it measured.
    cleanup();
    show(turn([call("t4", "Edit", { stats: { kind: "diff", added: 2, removed: 0 } })]));
    expect(
      screen.getByRole("button", { name: /Edit target/ }).querySelector(".m")?.textContent,
    ).toBe("+2 −0");
  });

  it("keeps a call's details open when the next call folds it", () => {
    const first = turn([call("t1", "Read")]);
    const { rerender } = show(first);
    fireEvent.click(screen.getByRole("button", { name: /Read target/ }));
    expect(screen.getByRole("region").textContent).toContain("output of t1");

    rerender(
      block(
        turn([call("t1", "Read"), call("t2", "Bash", { status: "running", completed_at: null })]),
      ),
    );
    const fold = screen.getByRole("button", { name: /^2 tool calls/ });
    expect(fold.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByRole("region").textContent).toContain("output of t1");

    // Closing the fold is remembered over the open call inside it.
    fireEvent.click(fold);
    expect(fold.getAttribute("aria-expanded")).toBe("false");
    rerender(
      block(
        turn([
          call("t1", "Read"),
          call("t2", "Bash"),
          call("t3", "Grep", { status: "running", completed_at: null }),
        ]),
      ),
    );
    expect(
      screen.getByRole("button", { name: /^3 tool calls/ }).getAttribute("aria-expanded"),
    ).toBe("false");
  });

  it("opens a call in one thread only, even when another reuses its id", () => {
    show(turn([call("call_1", "Read")]), "thread_1");
    fireEvent.click(screen.getByRole("button", { name: /Read target/ }));
    expect(screen.getByRole("region")).toBeTruthy();
    cleanup();

    show(turn([call("call_1", "Read")]), "thread_2");
    const row = screen.getByRole("button", { name: /Read target/ });
    expect(row.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("region")).toBeNull();
    cleanup();

    // Its own thread still remembers it.
    show(turn([call("call_1", "Read")]), "thread_1");
    expect(screen.getByRole("button", { name: /Read target/ }).getAttribute("aria-expanded")).toBe(
      "true",
    );
  });

  it("keeps a fold that opened around an open call open after that call closes", () => {
    const { rerender } = show(turn([call("t1", "Read")]));
    fireEvent.click(screen.getByRole("button", { name: /Read target/ }));
    rerender(
      block(
        turn([call("t1", "Read"), call("t2", "Bash", { status: "running", completed_at: null })]),
      ),
    );
    const fold = screen.getByRole("button", { name: /^2 tool calls/ });
    expect(fold.getAttribute("aria-expanded")).toBe("true");

    // Closing the call inside is not closing the fold, even after the turn re-renders.
    fireEvent.click(screen.getByRole("button", { name: /Read target/ }));
    rerender(block(turn([call("t1", "Read"), call("t2", "Bash")])));
    expect(
      screen.getByRole("button", { name: /^2 tool calls/ }).getAttribute("aria-expanded"),
    ).toBe("true");
    expect(screen.getAllByRole("button", { name: /target/ })).toHaveLength(2);
  });

  it("shows the whole summary in the details when there is no input to show", () => {
    const title = `Read ${"very/".repeat(30)}deep/file.rs`;
    show(turn([call("t1", "read_file", { summary: title, input: null, output: "fn main() {}" })]));
    fireEvent.click(screen.getByRole("button", { name: /Read file/ }));
    const detail = screen.getByRole("region");
    expect(detail.textContent).toContain(title);
    expect(detail.textContent).toContain("fn main() {}");
    // The row's own name already reads the summary out; the well does not repeat it aloud.
    const repeat = [...detail.querySelectorAll("p")].find((node) => node.textContent === title);
    expect(repeat?.closest("[aria-hidden='true']")).toBeTruthy();

    // With an input, its fields carry the target and the summary is not repeated.
    cleanup();
    show(turn([call("t2", "Grep")]));
    fireEvent.click(screen.getByRole("button", { name: /Grep target/ }));
    expect(screen.getByRole("region").textContent).not.toContain("Grep target");
  });
});
