import { describe, expect, it } from "vitest";

import type { StreamTurn } from "@/lib/store/projection";
import { currentEntry, stepFrom, TimelineReader, timelineEntries, timelineMarks } from "./timeline";

function turn(id: string, over: Partial<StreamTurn> = {}): StreamTurn {
  return {
    id,
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items: [],
    usage: null,
    changes: null,
    ...over,
  };
}

function asked(id: string, text: string): StreamTurn {
  return turn(id, {
    items: [
      { kind: "message", itemId: `${id}-m`, role: "user", text, attachments: [], streaming: false },
    ],
  });
}

const thread = [
  asked("cue:user:1", "First\n  question"),
  turn("t1"),
  turn("switch", { divider: true }),
  asked("cue:user:2", "Second"),
  turn("t2"),
  turn("t3"),
];

describe("a thread's timeline", () => {
  it("marks each turn an agent ran, with the message that began it", () => {
    expect(timelineEntries(thread)).toEqual([
      { id: "t1", row: 1, number: 1, prompt: "First question" },
      { id: "t2", row: 4, number: 2, prompt: "Second" },
      { id: "t3", row: 5, number: 3, prompt: "" },
    ]);
  });

  it("cuts a long message without splitting a character", () => {
    const [entry] = timelineEntries([asked("cue:user:1", "😀".repeat(400)), turn("t1")]);
    expect([...(entry?.prompt ?? "")]).toHaveLength(120);
    expect(entry?.prompt.endsWith("😀…")).toBe(true);
  });

  it("answers the same entries while only a reply streams", () => {
    const reader = new TimelineReader();
    const first = reader.read(thread);
    expect(reader.read([...thread.slice(0, -1), turn("t3", { status: "running" })])).toBe(first);
    expect(reader.read([...thread, turn("t4")])).not.toBe(first);
  });

  it("steps from where the reader is", () => {
    const entries = timelineEntries(thread);
    const at = (row: number, inside = false, atEnd = false) => ({ row, inside, atEnd });
    expect(stepFrom(entries, at(4), -1)?.id).toBe("t1");
    // Partway through a turn, back is its own start.
    expect(stepFrom(entries, at(4, true), -1)?.id).toBe("t2");
    expect(stepFrom(entries, at(4), 1)?.id).toBe("t3");
    expect(stepFrom(entries, at(1), -1)).toBeNull();
    expect(stepFrom(entries, at(4, false, true), 1)).toBeNull();
    expect(currentEntry(entries, at(3))?.id).toBe("t2");
    expect(currentEntry(entries, at(1, false, true))?.id).toBe("t3");
    expect(currentEntry([], at(0))).toBeNull();
  });

  it("shares many turns out over the marks there is room for", () => {
    const entries = timelineEntries(Array.from({ length: 103 }, (_, index) => turn(`t${index}`)));
    const marks = timelineMarks(entries, 10);
    expect(marks).toHaveLength(10);
    expect(marks[0]?.first.number).toBe(1);
    expect(marks.at(-1)?.last.number).toBe(103);
    for (let index = 1; index < marks.length; index += 1) {
      expect(marks[index]?.first.number).toBe((marks[index - 1]?.last.number ?? 0) + 1);
    }
    expect(timelineMarks(entries.slice(0, 3), 10)).toHaveLength(3);
    expect(timelineMarks(entries, 0)).toEqual([]);
  });
});
