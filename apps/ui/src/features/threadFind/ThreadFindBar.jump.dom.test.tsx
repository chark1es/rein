// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn, ThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

const mock = vi.hoisted(() => ({
  log: null as Partial<ThreadLog> | null,
  loadEarlierUntil: vi.fn(async () => undefined),
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ logs: mock.log ? { th: mock.log } : {} }),
  loadEarlierUntil: mock.loadEarlierUntil,
}));

import { closeThreadFind, getThreadFind, openThreadFind } from "./store";
import { FIND_ROW_EVENT, ThreadFindBar } from "./ThreadFindBar";

await ensureNamespaces(["thread"]);

beforeAll(() => installPopupStubs());

let rows: number[] = [];
const record = (event: Event) => {
  rows.push((event as CustomEvent<{ row: number }>).detail.row);
};

beforeEach(() => {
  rows = [];
  window.addEventListener(FIND_ROW_EVENT, record);
});

afterEach(() => {
  act(() => closeThreadFind());
  cleanup();
  window.removeEventListener(FIND_ROW_EVENT, record);
  vi.clearAllMocks();
  mock.log = null;
});

function reply(id: string, itemId: string, text: string): StreamTurn {
  return {
    id,
    startedAt: "2026-12-30T09:00:00Z",
    status: "completed",
    items: [
      { kind: "message", itemId, role: "assistant", text, attachments: [], streaming: false },
    ],
    usage: null,
    changes: null,
  };
}

const target = { turnId: "u4", itemId: "m6", quote: "deploy now", terms: ["deploy"] };
const named = reply("u4", "m6", "first deploy. Then deploy now");
const older = [reply("u1", "m1", "deploy before"), named, reply("u5", "m6", "deploy after")];
const newest = [reply("u8", "m8", "deploy later"), reply("u9", "m9", "done")];

const bar = (turns: StreamTurn[], threadId = "th") => (
  <ThreadFindBar threadId={threadId} turns={turns} root={null} />
);
const count = () => document.querySelector(".q-find-count")?.textContent;
const field = () => screen.getByRole("textbox", { name: "Find in thread" });

describe("Find opened on a search result (ADR-314)", () => {
  it("reads back to the named message and stands on the quoted occurrence", () => {
    mock.log = { earlier: 40, loaded: true };
    const view = render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    // The newest turns have the words, and are not what was chosen.
    expect(rows).toEqual([]);
    expect(count()).toBe("Looking…");
    const [, found] = mock.loadEarlierUntil.mock.calls[0] as unknown as [
      string,
      (turns: StreamTurn[]) => boolean,
    ];
    expect(found(newest)).toBe(false);
    expect(found([...older, ...newest])).toBe(true);

    mock.log = { loaded: true };
    view.rerender(bar([...older, ...newest]));
    expect(rows).toEqual([1]);
    expect(count()).toBe("3 of 5");
    expect(getThreadFind().jump).toBeNull();
    // From there on it is a search like any other.
    fireEvent.keyDown(field(), { key: "Enter" });
    expect(count()).toBe("4 of 5");
  });

  it("says that the message is gone, and chooses no other one", () => {
    mock.log = { loaded: true };
    render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    expect(count()).toBe("Message gone");
    expect(screen.getByRole("status").textContent).toBe("That message is no longer in this thread");
    expect(rows).toEqual([]);
    fireEvent.keyDown(field(), { key: "Enter" });
    expect(count()).toBe("1 of 1");
    expect(rows).toEqual([0]);
  });

  it("looks on when the thread was read again from a later end", () => {
    mock.log = { earlier: 40, loaded: true };
    const view = render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    // A skipped gap: only its newest turns are here, and the old end is before them.
    mock.log = { earlier: 90, loaded: true, cutTurns: [] };
    view.rerender(bar([reply("u40", "m40", "later still")]));
    expect(count()).toBe("Looking…");
    mock.log = { loaded: true };
    view.rerender(bar([...older, ...newest, reply("u40", "m40", "later still")]));
    expect(rows).toEqual([1]);
  });

  it("gives up on a rewind also while older turns are still to read", () => {
    mock.log = { earlier: 40, loaded: true };
    const view = render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    mock.log = { earlier: 40, loaded: true, cutTurns: ["u9"] };
    view.rerender(bar([newest[0] as StreamTurn]));
    expect(count()).toBe("Message gone");
  });

  it("reads out that older messages could not be loaded", () => {
    mock.log = { earlier: 40, loaded: true, earlierFailed: true };
    render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    expect(count()).toBe("Not loaded");
    expect(screen.getByRole("status").textContent).toBe("Older messages could not be loaded");
  });

  it("gives up on a rewind while it reads", () => {
    mock.log = { earlier: 40, loaded: true };
    const view = render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    mock.log = { loaded: true };
    view.rerender(bar([...older, newest[0] as StreamTurn]));
    expect(count()).toBe("Message gone");
    expect(rows).toEqual([]);
  });

  it("gives up on another query, and does not go there later", () => {
    mock.log = { earlier: 40, loaded: true };
    const view = render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    fireEvent.change(field(), { target: { value: "deploy l" } });
    fireEvent.change(field(), { target: { value: "deploy" } });
    mock.log = { loaded: true };
    view.rerender(bar([...older, ...newest]));
    expect(rows).not.toContain(1);
  });

  it("gives up when another thread is opened", () => {
    mock.log = { earlier: 40, loaded: true };
    const view = render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    view.rerender(bar(newest, "other"));
    expect(getThreadFind().jump).toBeNull();
  });

  it("is not ended by the thread that is on its way out", () => {
    mock.log = { earlier: 40, loaded: true };
    const view = render(bar(newest, "before"));
    // A target of its own, as each chosen result has: this one was not begun yet.
    act(() => openThreadFind("th", "deploy", { ...target }));
    expect(getThreadFind().jump).not.toBeNull();
    mock.log = { loaded: true };
    view.rerender(bar([...older, ...newest]));
    expect(rows).toEqual([1]);
  });

  it("shows the message, and no other one, when the words cannot be found in it", () => {
    mock.log = { loaded: true };
    render(bar([reply("u1", "m1", "deploy before"), reply("u4", "m6", "rewritten since")]));
    act(() => openThreadFind("th", "deploy", target));
    expect(rows).toEqual([1]);
    expect(count()).toBe("No matches");
  });

  it("waits for the thread itself where only this device's copy is on screen", () => {
    mock.log = { loaded: true, cached: true };
    const view = render(bar([...older, ...newest]));
    act(() => openThreadFind("th", "deploy", target));
    expect(rows).toEqual([]);
    expect(count()).toBe("Looking…");
    mock.log = { loaded: true };
    view.rerender(bar([...older, ...newest]));
    expect(rows).toEqual([1]);
  });

  it("goes by a word the message has whole where a line break parts the phrase", () => {
    mock.log = { loaded: true };
    render(bar([reply("u1", "m1", "login page"), reply("u4", "m6", "the login\npage")]));
    act(() =>
      openThreadFind("th", "login page", {
        ...target,
        quote: "the login page",
        terms: ["login page", "login", "page"],
      }),
    );
    expect(getThreadFind().query).toBe("login");
    expect(count()).toBe("2 of 2");
    expect(rows.at(-1)).toBe(1);
  });

  it("does not take a held Enter for a step while it looks", () => {
    mock.log = { earlier: 40, loaded: true };
    render(bar(newest));
    act(() => openThreadFind("th", "deploy", target));
    fireEvent.keyDown(field(), { key: "Enter", repeat: true });
    expect(count()).toBe("Looking…");
  });
});
