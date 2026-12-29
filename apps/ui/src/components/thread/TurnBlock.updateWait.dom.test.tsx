// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { Event } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { createThreadLog, foldEvent, type StreamTurn } from "@/lib/store/projection";
import { TurnBlock } from "./TurnBlock";

await ensureNamespaces(["thread", "composer", "ide"]);

afterEach(cleanup);

const USAGE = {
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  cost_micros: 0,
  duration_ms: 0,
  generation_ms: 0,
  tps: 0,
};

const WAITING =
  "Codex is being updated on this computer. This turn starts once the update finishes.";

/** The turn the events fold into, as a live stream or a replay would. */
function folded(events: Event[]): StreamTurn {
  let log = createThreadLog();
  for (const event of events) log = foldEvent(log, event);
  const turn = log.turns.find((candidate) => candidate.id === "turn_1");
  if (!turn) throw new Error("no turn");
  return turn as StreamTurn;
}

function view(turn: StreamTurn) {
  return render(
    <TurnBlock
      turn={turn}
      turns={[turn]}
      threadId="t1"
      host="host_1"
      workspace="/work"
      title="Update wait"
      agentState="idle"
      onReply={() => {}}
    />,
  );
}

const started: Event = {
  type: "turn_started",
  thread_id: "t1",
  turn_id: "turn_1",
  started_at: "2026-01-01T00:00:00.000Z",
  harness: "codex",
} as Event;
const notice: Event = {
  type: "error",
  thread_id: "t1",
  message: WAITING,
  hint: null,
  retryable: false,
};
const replied: Event = {
  type: "item_completed",
  thread_id: "t1",
  turn_id: "turn_1",
  item: {
    kind: "message",
    item_id: "reply_1",
    role: "assistant",
    text: "Done.",
    attachments: [],
  },
  at: "2026-01-01T00:00:01.000Z",
} as Event;
const completed: Event = {
  type: "turn_completed",
  thread_id: "t1",
  turn_id: "turn_1",
  status: "completed",
  usage: USAGE,
} as Event;

describe("a turn waiting for its CLI's update (ADR-227)", () => {
  it("shows the wait as a quiet line, not an error, while the turn waits", () => {
    const { container } = view(folded([started, notice]));
    expect(container.querySelector(".q-banner.err")).toBeNull();
    const line = container.querySelector('[role="status"]');
    expect(line?.textContent).toContain("Codex is being updated on this computer");
  });

  it("leaves no row once the turn succeeded, live or replayed", () => {
    // The same fold serves a live stream and a replayed journal.
    const turn = folded([started, notice, replied, completed]);
    expect(turn.items.some((item) => item.kind === "error")).toBe(true);
    const { container } = view(turn);
    expect(container.querySelector(".q-banner.err")).toBeNull();
    expect(container.textContent).not.toContain("being updated");
    expect(container.textContent).toContain("Done.");
  });

  it("still shows a real failure in red", () => {
    const failed: Event = {
      type: "error",
      thread_id: "t1",
      message: "The Codex update on this computer is still running, so this turn did not start.",
      hint: "Send the message again once the update finishes.",
      retryable: true,
    };
    const { container } = view(
      folded([started, notice, failed, { ...completed, status: "failed" } as Event]),
    );
    expect(container.querySelector(".q-banner.err")?.textContent).toContain(
      "still running, so this turn did not start",
    );
    expect(container.textContent).not.toContain("being updated");
  });
});

describe("session notices", () => {
  const message = "A hook didn't answer in time, so it didn't check this action.";
  const legacy = { type: "error", thread_id: "t1", message, hint: null, retryable: false } as const;

  it("shows a live diagnostic as a status line", () => {
    const { container } = view(
      folded([started, { type: "system_notice", thread_id: "t1", message }]),
    );
    expect(container.querySelector('.q-system-notice[role="status"]')?.textContent).toBe(message);
    expect(container.querySelector(".q-banner.err")).toBeNull();
  });

  it("keeps both new and legacy notices visible after a successful turn", () => {
    const { container } = view(
      folded([
        started,
        legacy,
        { type: "system_notice", thread_id: "t1", message: "Another notice." },
        replied,
        completed,
      ]),
    );
    const rows = container.querySelectorAll(".q-system-notice");
    expect(Array.from(rows, (row) => row.textContent)).toEqual([message, "Another notice."]);
    expect(container.querySelector(".q-banner.err")).toBeNull();
    expect(container.textContent).toContain("Done.");
  });

  it("still shows a hook failure with a recovery hint as an error", () => {
    const { container } = view(
      folded([started, { ...legacy, hint: "Check the hook configuration." }]),
    );
    expect(container.querySelector(".q-banner.err")?.textContent).toContain(message);
  });
});
