import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { Event, ThreadSummary, Usage } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { createThreadLog, foldEvent, type StreamTurn, type TurnItem } from "@/lib/store/projection";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide", "thread"]);

const usage: Usage = {
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  cost_micros: 0,
  duration_ms: 0,
  generation_ms: 0,
  tps: 0,
};

const summary: ThreadSummary = {
  thread_id: "thread_1",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Stopped",
  workspace_path: "/work",
  model: "claude-sonnet",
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
  agent_state: "done",
  usage,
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
};

/** A turn whose only item is the user's prompt, as before the agent spoke. */
function userOnlyTurn(status: StreamTurn["status"]): StreamTurn {
  return {
    id: "turn_1",
    startedAt: "2026-01-01T00:00:00Z",
    status,
    items: [
      {
        kind: "message",
        itemId: "item_1",
        role: "user",
        text: "ship it",
        attachments: [],
        streaming: false,
      },
    ],
    usage: null,
    changes: null,
  };
}

function render(turn: StreamTurn): string {
  return renderToStaticMarkup(
    <TurnBlock
      turn={turn}
      turns={[turn]}
      threadId="thread_1"
      {...turnSummaryProps(summary)}
      onReply={() => {}}
    />,
  );
}

describe("TurnBlock", () => {
  it("has no per-turn header, and puts Fork beside Copy under the final reply", () => {
    const markup = render({
      ...userOnlyTurn("completed"),
      items: [
        ...userOnlyTurn("completed").items,
        {
          kind: "message",
          itemId: "item_2",
          role: "assistant",
          text: "shipped",
          attachments: [],
          streaming: false,
        },
      ],
    });
    // No "Claude Code · 00:00" line above the turn.
    expect(markup).not.toContain("<b>Claude Code</b>");
    expect(markup).not.toContain("host_1");
    const foot = markup.slice(markup.indexOf("q-msg-foot"));
    expect(foot).toContain('aria-label="Turn actions"');
  });

  it("still offers Fork on a finished turn that has no words", () => {
    const markup = render({
      ...userOnlyTurn("completed"),
      items: [
        ...userOnlyTurn("completed").items,
        {
          kind: "plan",
          itemId: "plan_1",
          entries: [{ content: "Write the test", status: "completed", priority: "medium" }],
        },
      ],
    });
    expect(markup).toContain('aria-label="Turn actions"');
  });

  it("shows the stopped notice when a token limit ends the turn before any output", () => {
    const markup = render(userOnlyTurn("token_limit"));
    expect(markup).toContain("Stopped: the agent hit its token limit.");
    expect(markup).not.toContain("Nothing after this ran.");
  });

  it("offers Reply, not a resend, for a stopped turn", () => {
    const markup = render(userOnlyTurn("token_limit"));
    expect(markup).toContain("Reply");
    expect(markup).not.toContain("Retry");
  });

  it("shows the stopped notice when a turn limit ends the turn before any output", () => {
    expect(render(userOnlyTurn("turn_limit"))).toContain(
      "Stopped: the agent hit its turn-request limit.",
    );
  });

  it("leaves a running user turn without a stopped notice", () => {
    expect(render(userOnlyTurn("running"))).not.toContain("Stopped:");
  });

  it("shows a copied import as finished history, never as an interrupted turn", () => {
    const threadId = "thread_import";
    const turnId = "turn_import";
    const events: Event[] = [
      {
        type: "turn_started",
        thread_id: threadId,
        turn_id: turnId,
        started_at: "2026-08-24T09:00:00.000Z",
      },
      {
        type: "item_completed",
        thread_id: threadId,
        turn_id: turnId,
        item: {
          kind: "message",
          item_id: "import_prompt",
          role: "user",
          text: "an earlier request",
          attachments: [],
        },
        at: "2026-08-24T09:00:00.000Z",
      },
      {
        type: "item_completed",
        thread_id: threadId,
        turn_id: turnId,
        item: {
          kind: "message",
          item_id: "import_reply",
          role: "assistant",
          text: "the newest reply",
          attachments: [],
        },
        at: "2026-08-24T09:05:00.000Z",
      },
      // A fork of an imported conversation keeps the finished status: the
      // copied turn has no completion of its own in the source, and the
      // daemon records it as completed.
      {
        type: "turn_completed",
        thread_id: threadId,
        turn_id: turnId,
        usage,
        status: "completed",
      },
    ];
    let log = createThreadLog();
    for (const event of events) log = foldEvent(log, event);
    const turn = log.turns.find((candidate) => candidate.id === turnId);
    expect(turn?.imported).toBe(true);
    expect(turn?.status).toBe("completed");
    if (!turn) throw new Error("the copied turn is in the projection");
    const markup = render(turn);
    expect(markup).toContain("the newest reply");
    expect(markup).not.toContain("The turn was interrupted");
    expect(markup).not.toContain("Nothing after this ran.");
  });

  it("shows plan steps and their status quietly", () => {
    const markup = render({
      ...userOnlyTurn("running"),
      items: [
        {
          kind: "plan",
          itemId: "plan:turn_1",
          entries: [
            { content: "Inspect the workspace", status: "completed", priority: "high" },
            { content: "Implement the fix", status: "in_progress", priority: "medium" },
            { content: "Run the tests", status: "pending", priority: "low" },
          ],
        },
      ],
    });
    expect(markup).toContain("Plan");
    expect(markup).toContain("Inspect the workspace");
    expect(markup).toContain("Implement the fix");
    expect(markup).toContain("Run the tests");
    expect(markup).toContain('data-status="completed"');
    expect(markup).toContain('data-status="in_progress"');
    expect(markup).toContain('data-status="pending"');
    expect(markup).toContain("(done)");
    expect(markup).toContain("(in progress)");
  });

  it("marks a step in progress with a neutral mark, not the accent", () => {
    const css = readFileSync(new URL("../../styles/threadDetails.css", import.meta.url), "utf8");
    const start = css.indexOf('.q-plan .q-plan-step[data-status="in_progress"] .q-plan-mark');
    expect(start).toBeGreaterThan(-1);
    const rule = css.slice(start, css.indexOf("}", start));
    // Blue means "you are needed"; the agent working through a plan is not a
    // request for attention.
    expect(rule).not.toMatch(/--accent/);
    expect(rule).toMatch(/--fg/);
  });

  it("gives the per-turn fork control a 44 px target on phones", () => {
    const css = readFileSync(new URL("../../styles/threadDetails.css", import.meta.url), "utf8");
    const start = css.indexOf("@media (max-width: 720px) {\n  .q-turn-menu {");
    expect(start).toBeGreaterThan(-1);
    const rule = css.slice(start, css.indexOf("}", start) + 1);
    // A thumb needs the whole square; the glyph inside stays 14 px.
    expect(rule).toMatch(/width:\s*44px/);
    expect(rule).toMatch(/height:\s*44px/);
  });

  it("offers Reply, not a resend, after a failed or interrupted turn", () => {
    for (const status of ["failed", "interrupted"] as const) {
      const markup = render({
        ...userOnlyTurn(status),
        items: [
          ...userOnlyTurn(status).items,
          {
            kind: "message",
            itemId: "item_2",
            role: "assistant",
            text: "partial output",
            attachments: [],
            streaming: false,
          },
        ],
      });
      expect(markup).toContain("Reply");
      expect(markup).not.toContain("Retry");
    }
  });

  it("never calls an imported reply live, even while the agent state is active", () => {
    const turn: StreamTurn = {
      ...userOnlyTurn("running"),
      imported: true,
      items: [
        {
          kind: "message",
          itemId: "item_2",
          role: "assistant",
          text: "the reply imported from Claude Code",
          attachments: [],
          streaming: false,
        },
      ],
    };
    const markup = renderToStaticMarkup(
      <TurnBlock
        turn={turn}
        turns={[turn]}
        threadId="thread_1"
        {...turnSummaryProps({ ...summary, tab: "working", agent_state: "thinking" })}
        onReply={() => {}}
        staleAt={Date.now()}
      />,
    );
    expect(markup).not.toContain("q-live-state");
    expect(markup).not.toContain("Stream paused");
  });

  it("does not call a running turn live when the agent state is not active", () => {
    const markup = renderToStaticMarkup(
      <TurnBlock
        turn={{
          ...userOnlyTurn("running"),
          items: [
            ...userOnlyTurn("running").items,
            {
              kind: "message",
              itemId: "item_2",
              role: "assistant",
              text: "a reply",
              attachments: [],
              streaming: false,
            },
          ],
        }}
        turns={[]}
        threadId="thread_1"
        {...turnSummaryProps({ ...summary, tab: "working", agent_state: "idle" })}
        onReply={() => {}}
      />,
    );
    expect(markup).not.toContain("q-live-state");
  });

  it("keeps the live line for a turn the agent is working on", () => {
    const markup = renderToStaticMarkup(
      <TurnBlock
        turn={{
          ...userOnlyTurn("running"),
          items: [
            ...userOnlyTurn("running").items,
            {
              kind: "message",
              itemId: "item_2",
              role: "assistant",
              text: "working on it",
              attachments: [],
              streaming: true,
            },
          ],
        }}
        turns={[]}
        threadId="thread_1"
        {...turnSummaryProps({ ...summary, tab: "working", agent_state: "thinking" })}
        onReply={() => {}}
      />,
    );
    expect(markup).toContain("q-live-state");
    expect(markup).toContain("Thinking");
    expect(markup).not.toContain("live<");
    expect(markup).not.toContain(`on ${summary.host}`);
  });

  it("keeps one foot under the last reply, with the live line and then the actions in it", () => {
    const reply = (streaming: boolean): TurnItem => ({
      kind: "message",
      itemId: "item_2",
      role: "assistant",
      text: "working on it",
      attachments: [],
      streaming,
    });
    const show = (turn: StreamTurn, agent_state: ThreadSummary["agent_state"]) =>
      renderToStaticMarkup(
        <TurnBlock
          turn={turn}
          turns={[turn]}
          threadId="thread_1"
          {...turnSummaryProps({ ...summary, tab: "working", agent_state })}
          onReply={() => {}}
        />,
      );
    const feet = (markup: string) => markup.split('class="q-msg-foot"').length - 1;
    const cue = userOnlyTurn("running").items;

    // From the first word on there is a foot, and what the agent does is in
    // it, not in a line of its own that would go when the reply ends.
    const streaming = show(
      { ...userOnlyTurn("running"), items: [...cue, reply(true)] },
      "thinking",
    );
    expect(feet(streaming)).toBe(1);
    expect(streaming).toMatch(/class="q-msg-foot"><div class="q-live-line q-live-state">/);
    // The reply's own: the prompt above it has a Copy from the start.
    expect(streaming.slice(streaming.indexOf('data-find-item="item_2"'))).not.toContain(
      'aria-label="Copy message"',
    );

    const ended = show({ ...userOnlyTurn("completed"), items: [...cue, reply(false)] }, "done");
    expect(feet(ended)).toBe(1);
    expect(ended).not.toContain("q-live-line");
    expect(ended.slice(ended.indexOf("q-msg-foot"))).toContain('aria-label="Copy message"');

    // Something else came after the reply: the live line follows it, in a row
    // as tall as the foot a next reply brings.
    const planned = show(
      {
        ...userOnlyTurn("running"),
        items: [
          ...cue,
          reply(false),
          {
            kind: "plan",
            itemId: "plan_1",
            entries: [{ content: "Write the test", status: "pending", priority: "medium" }],
          },
        ],
      },
      "thinking",
    );
    expect(feet(planned)).toBe(2);
    expect(planned.indexOf("q-live-state")).toBeGreaterThan(planned.indexOf("Write the test"));
  });

  it("says the provider is retrying, with its count, instead of what the agent does", () => {
    const retrying = (provider_retry: ThreadSummary["provider_retry"], agent_state = "idle") =>
      renderToStaticMarkup(
        <TurnBlock
          turn={userOnlyTurn("running")}
          turns={[]}
          threadId="thread_1"
          {...turnSummaryProps({
            ...summary,
            tab: "working",
            agent_state: agent_state as ThreadSummary["agent_state"],
            ...(provider_retry ? { provider_retry } : {}),
          })}
          onReply={() => {}}
        />,
      );
    const message = "Codex is retrying a failed request: Reconnecting... 2/5";
    const counted = retrying({ message, attempt: 2, max_attempts: 5 });
    expect(counted).toContain("q-live-state");
    expect(counted).toContain("Retrying (2/5)");
    expect(counted).toContain(`title="${message}"`);
    expect(retrying({ message, attempt: 3 }, "thinking")).toContain("Retrying (attempt 3)");
    expect(retrying({ message })).toContain("Retrying<");
    // No retry: nothing new on a turn with no reply yet, as before.
    expect(retrying(undefined, "thinking")).not.toContain("q-live-state");
    // After some output the retry takes the live line's place.
    const replied = renderToStaticMarkup(
      <TurnBlock
        turn={{
          ...userOnlyTurn("running"),
          items: [
            ...userOnlyTurn("running").items,
            {
              kind: "message",
              itemId: "item_2",
              role: "assistant",
              text: "working on it",
              attachments: [],
              streaming: true,
            },
          ],
        }}
        turns={[]}
        threadId="thread_1"
        {...turnSummaryProps({
          ...summary,
          tab: "working",
          agent_state: "thinking",
          provider_retry: { message, attempt: 4, max_attempts: 10 },
        })}
        onReply={() => {}}
      />,
    );
    expect(replied).toContain("Retrying (4/10)");
    expect(replied).not.toContain("Thinking");
    // A finished turn never shows a retry.
    expect(
      renderToStaticMarkup(
        <TurnBlock
          turn={userOnlyTurn("completed")}
          turns={[]}
          threadId="thread_1"
          {...turnSummaryProps({
            ...summary,
            provider_retry: { message, attempt: 1, max_attempts: 5 },
          })}
          onReply={() => {}}
        />,
      ),
    ).not.toContain("Retrying");
  });
});

describe("Goal prompts (ADR-144)", () => {
  it("show as rein's, on one line, with no Edit from here", () => {
    const markup = renderToStaticMarkup(
      <TurnBlock
        turn={{
          ...userOnlyTurn("completed"),
          items: [
            {
              kind: "message",
              itemId: "item_goal_0190abc_0190def",
              role: "user",
              text: "Continue working toward the goal (turn 3 of 20): ship it\n\nEnd your reply with GOAL MET.",
              attachments: [],
              streaming: false,
            },
            {
              kind: "message",
              itemId: "item_reply",
              role: "assistant",
              text: "Fixed the retry.",
              attachments: [],
              streaming: false,
            },
          ],
        }}
        turns={[]}
        threadId="thread_1"
        {...turnSummaryProps(summary)}
        onReply={() => {}}
        onEditFromHere={() => {}}
      />,
    );
    expect(markup).toContain("q-goal-prompt");
    // Opus P2 (round 2): the line says what it is, so the turn number fits
    // a phone; the prompt itself waits behind the toggle.
    expect(markup).toContain("Goal · turn 3 of 20");
    expect(markup).not.toContain("Continue working toward the goal");
    expect(markup).not.toContain("q-bubble");
    expect(markup).not.toContain("Edit from here");
    expect(markup).not.toContain("End your reply with GOAL MET.");
    expect(markup).toContain("Show prompt");
  });

  it("names the first prompt and a clear sent to the harness's own goal", () => {
    const row = (itemId: string, text: string) =>
      renderToStaticMarkup(
        <TurnBlock
          turn={{
            ...userOnlyTurn("completed"),
            items: [
              { kind: "message", itemId, role: "user", text, attachments: [], streaming: false },
            ],
          }}
          turns={[]}
          threadId="thread_1"
          {...turnSummaryProps(summary)}
          onReply={() => {}}
          onEditFromHere={() => {}}
        />,
      );
    const set = row(
      "item_goal_0190abc_0190def",
      "Goal: ship it\n\nKeep working until this goal is fully met.",
    );
    expect(set).toContain("Goal set");
    expect(set).not.toContain("Goal: ship it");
    const cleared = row("item_goalctl_0190abc_0190def", "/goal clear");
    expect(cleared).toContain("q-goal-prompt");
    expect(cleared).toContain("Goal cleared");
  });
});

describe("Edit from here", () => {
  it("sits under a sent message and names the message it would rewind", () => {
    const onEdit = vi.fn();
    const markup = renderToStaticMarkup(
      <TurnBlock
        turn={userOnlyTurn("completed")}
        turns={[]}
        threadId="thread_1"
        {...turnSummaryProps(summary)}
        onReply={() => {}}
        onEditFromHere={onEdit}
      />,
    );
    expect(markup).toContain("Edit from here");
    expect(markup).not.toContain("disabled");
  });

  it("is disabled with its reason while the thread cannot rewind", () => {
    const markup = renderToStaticMarkup(
      <TurnBlock
        turn={userOnlyTurn("completed")}
        turns={[]}
        threadId="thread_1"
        {...turnSummaryProps(summary)}
        onReply={() => {}}
        onEditFromHere={() => {}}
        editDisabledReason="Wait for the current turn to finish, or stop it first."
      />,
    );
    expect(markup).toContain("Wait for the current turn to finish");
    expect(markup).toContain("disabled");
  });

  it("is offered on a turn's cue, never on a steered message inside it", () => {
    const markup = renderToStaticMarkup(
      <TurnBlock
        turn={{
          ...userOnlyTurn("completed"),
          items: [
            {
              kind: "message",
              itemId: "item_cue",
              role: "user",
              text: "send B",
              attachments: [],
              streaming: false,
            },
            {
              kind: "message",
              itemId: "item_steer",
              role: "user",
              text: "steer C",
              attachments: [],
              streaming: false,
            },
            {
              kind: "message",
              itemId: "item_reply",
              role: "assistant",
              text: "reply",
              attachments: [],
              streaming: false,
            },
          ],
        }}
        turns={[]}
        threadId="thread_1"
        {...turnSummaryProps(summary)}
        onReply={() => {}}
        onEditFromHere={() => {}}
      />,
    );
    expect(markup.match(/Edit from here/g)).toHaveLength(1);
  });
});
