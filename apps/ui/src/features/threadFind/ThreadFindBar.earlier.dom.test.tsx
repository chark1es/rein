// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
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

import { closeThreadFind, openThreadFind } from "./store";
import { ThreadFindBar } from "./ThreadFindBar";

await ensureNamespaces(["thread"]);

beforeAll(() => installPopupStubs());

afterEach(() => {
  act(() => closeThreadFind());
  cleanup();
  vi.clearAllMocks();
  mock.log = null;
});

function message(id: string, text: string): StreamTurn {
  return {
    id,
    startedAt: "2026-11-18T09:00:00Z",
    status: "completed",
    items: [
      {
        kind: "message",
        itemId: `${id}_m`,
        role: "assistant",
        text,
        attachments: [],
        streaming: false,
      },
    ],
    usage: null,
    changes: null,
  };
}

const newest = [message("t8", "the newest reply"), message("t9", "and the last one")];

function mount() {
  const root = document.createElement("div");
  root.innerHTML = '<div class="q-stream"></div>';
  document.body.append(root);
  render(<ThreadFindBar threadId="th" turns={newest} root={root} />);
}

describe("Find in a thread read from its newest turns (ADR-229)", () => {
  it("reads older turns until the text turns up when none of the loaded ones has it", () => {
    mock.log = { earlier: 40, loaded: true };
    mount();
    act(() => openThreadFind("th", "the first prompt"));
    expect(mock.loadEarlierUntil).toHaveBeenCalledTimes(1);
    const [threadId, found] = mock.loadEarlierUntil.mock.calls[0] as unknown as [
      string,
      (turns: StreamTurn[]) => boolean,
    ];
    expect(threadId).toBe("th");
    expect(found(newest)).toBe(false);
    expect(found([message("t1", "This is the first prompt."), ...newest])).toBe(true);
  });

  it("reads nothing more when a loaded turn already matches, or nothing is older", () => {
    mock.log = { earlier: 40, loaded: true };
    mount();
    act(() => openThreadFind("th", "newest"));
    expect(mock.loadEarlierUntil).not.toHaveBeenCalled();
    act(() => closeThreadFind());
    cleanup();

    mock.log = { loaded: true };
    mount();
    act(() => openThreadFind("th", "the first prompt"));
    expect(mock.loadEarlierUntil).not.toHaveBeenCalled();
  });

  it("says that nothing was found only once the start is reached", () => {
    mock.log = { earlier: 40, loaded: true };
    const root = document.createElement("div");
    const bar = () => <ThreadFindBar threadId="th" turns={[...newest]} root={root} />;
    const view = render(bar());
    act(() => openThreadFind("th", "the first prompt"));
    expect(screen.getByRole("status").textContent).toBe("");
    mock.log = { loaded: true };
    view.rerender(bar());
    expect(screen.getByRole("status").textContent).toBe("No matches");
  });

  it("waits while an older page is already being read", () => {
    mock.log = { earlier: 40, loaded: true, loadingEarlier: true };
    mount();
    act(() => openThreadFind("th", "the first prompt"));
    expect(mock.loadEarlierUntil).not.toHaveBeenCalled();
  });
});
