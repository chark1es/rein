// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { installPopupStubs, stubPhoneLayout } from "@/test/popups";
import { measuredOrViewport } from "./streamRect";
import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide", "thread"]);

function turn(index: number): StreamTurn {
  return {
    id: `turn_${index}`,
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items: [
      {
        kind: "message",
        itemId: `item_${index}`,
        role: "assistant",
        text: `Reply number ${index}`,
        attachments: [],
        streaming: false,
      },
    ],
    usage: null,
    changes: null,
  };
}

const summary = {
  thread_id: "thread_1",
  host: "host_1",
  harness: "claude_code",
  title: "Long thread",
  agent_state: "done",
  queued_count: 0,
  usage: {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cost_micros: 0,
    duration_ms: 0,
    generation_ms: 0,
    tps: 0,
  },
} as unknown as ThreadSummary;

beforeAll(installPopupStubs);
afterEach(cleanup);

describe("ThreadStream before its scroller has a size", () => {
  it("still draws the newest turns instead of an empty stream", () => {
    stubPhoneLayout(true);
    // jsdom lays nothing out: the scroller measures 0 × 0, as a WebView's can
    // for a moment while a screen mounts or the keyboard resizes it.
    const turns = Array.from({ length: 40 }, (_, index) => turn(index));
    const { container } = render(
      <ThreadStream
        threadId="thread_1"
        summary={summary}
        turns={turns}
        pending={[]}
        onReply={() => undefined}
      />,
    );
    const rows = container.querySelectorAll(".q-vrow");
    expect(rows.length).toBeGreaterThan(0);
    expect(container.textContent).toContain("Reply number 39");
  });
});

describe("measuredOrViewport", () => {
  it("keeps a real measurement", () => {
    expect(measuredOrViewport({ width: 390, height: 600 }, 844)).toEqual({
      width: 390,
      height: 600,
    });
  });

  it("stands in the viewport's height for a scroller that measured nothing", () => {
    expect(measuredOrViewport({ width: 390, height: 0 }, 844)).toEqual({
      width: 390,
      height: 844,
    });
    expect(measuredOrViewport({ width: 0, height: 0 }, 0)).toEqual({ width: 0, height: 0 });
  });
});
