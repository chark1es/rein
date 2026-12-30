// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { MessageItem, StreamTurn } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide", "thread"]);

const original = window.matchMedia;

beforeAll(() => {
  installPopupStubs();
  // A browser on a phone: no hover, and the Web Share API.
  window.matchMedia = ((query: string) => ({
    matches: query.includes("hover: none"),
    media: query,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  })) as unknown as typeof window.matchMedia;
  vi.stubGlobal("navigator", { ...navigator, share: vi.fn(async () => undefined) });
  return () => {
    window.matchMedia = original;
    vi.unstubAllGlobals();
  };
});

afterEach(cleanup);

const summary = {
  thread_id: "thread_1",
  host: "atlas",
  harness: "claude_code",
  title: "Fix the login test",
  agent_state: "done",
} as unknown as ThreadSummary;

function reply(itemId: string, text: string): MessageItem {
  return { kind: "message", itemId, role: "assistant", text, attachments: [], streaming: false };
}

function turn(status: StreamTurn["status"]): StreamTurn {
  return {
    id: "turn_1",
    startedAt: "2026-01-01T00:00:00Z",
    status,
    items: [
      {
        kind: "message",
        itemId: "cue",
        role: "user",
        text: "fix it",
        attachments: [],
        streaming: false,
      },
      reply("first", "Looking at the test."),
      reply("last", "Fixed: the session cookie expired."),
      reply("blank", "  "),
    ],
    usage: null,
    changes: null,
  };
}

function show(status: StreamTurn["status"]) {
  const shown = turn(status);
  render(
    <TurnBlock
      turn={shown}
      turns={[shown]}
      threadId="thread_1"
      {...turnSummaryProps(summary)}
      onReply={() => undefined}
    />,
  );
}

describe("sharing a turn's answer", () => {
  it("offers Share on a finished turn's last reply only", () => {
    show("completed");
    const share = screen.getAllByRole("button", { name: "Share reply" });
    expect(share).toHaveLength(1);
    expect(share[0]?.closest(".q-msg")?.textContent).toContain(
      "Fixed: the session cookie expired.",
    );
  });

  it("offers no Share while the turn runs", () => {
    show("running");
    expect(screen.queryByRole("button", { name: "Share reply" })).toBeNull();
  });
});
