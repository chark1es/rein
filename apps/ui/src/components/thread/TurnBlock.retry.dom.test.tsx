// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide", "thread"]);

const message = "Claude is retrying a failed request: HTTP 529, overloaded_error";

const summary = {
  thread_id: "thread_retry",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Retry",
  workspace_path: "/work",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  agent_state: "thinking",
  tab: "working",
  provider_retry: { message, attempt: 2, max_attempts: 10 },
} as ThreadSummary;

const turn: StreamTurn = {
  id: "turn_1",
  startedAt: "2026-01-01T00:00:00Z",
  status: "running",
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

afterEach(cleanup);

describe("a provider retry on the live line", () => {
  it("shows the provider's words on a tap, since a phone cannot hover", () => {
    render(
      <TurnBlock
        turn={turn}
        turns={[turn]}
        threadId="thread_retry"
        {...turnSummaryProps(summary)}
        onReply={() => {}}
      />,
    );
    const toggle = screen.getByRole("button", { name: "Retrying (2/10)" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText(message)).toBeNull();
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText(message)).toBeTruthy();
    fireEvent.click(toggle);
    expect(screen.queryByText(message)).toBeNull();
  });
});
