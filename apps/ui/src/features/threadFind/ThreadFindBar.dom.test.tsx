// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { ToolCall } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";
import { closeThreadFind, getThreadFind, openThreadFind } from "./store";
import { FIND_ROW_EVENT, ThreadFindBar } from "./ThreadFindBar";

await ensureNamespaces(["thread"]);

beforeAll(() => installPopupStubs());

function message(index: number, text: string): StreamTurn {
  return {
    id: `t${index}`,
    startedAt: "2026-11-18T09:00:00Z",
    status: "completed",
    items: [
      {
        kind: "message",
        itemId: `m${index}`,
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

const turns: StreamTurn[] = Array.from({ length: 300 }, (_, index) =>
  message(index, index === 2 || index === 250 ? "the needle is here" : "nothing"),
);
turns.push({
  ...message(300, "tools"),
  items: [
    {
      kind: "tool",
      itemId: "tool_item",
      toolCall: {
        tool_call_id: "call_9",
        name: "Bash",
        summary: "",
        input: { command: "ls" },
        output: "needle.txt",
        status: "completed",
        started_at: "2026-11-18T09:00:00Z",
        completed_at: "2026-11-18T09:00:01Z",
        stats: null,
      } as unknown as ToolCall,
    },
  ],
});

/** Rows the stream was asked to bring on screen. */
function recordRows(): number[] {
  const rows: number[] = [];
  window.addEventListener(FIND_ROW_EVENT, (event) => {
    rows.push((event as CustomEvent<{ row: number }>).detail.row);
  });
  return rows;
}

afterEach(() => {
  act(() => closeThreadFind());
  cleanup();
});

describe("ThreadFindBar", () => {
  it("steps through matches in rows the stream has not rendered, and reveals tool output", () => {
    const rows = recordRows();
    // Only the first rows are in the DOM, as in a virtualized stream.
    const root = document.createElement("div");
    root.innerHTML =
      '<div class="q-stream"><div data-find-item="m2">the needle is here</div></div>';
    document.body.append(root);
    render(<ThreadFindBar threadId="th" turns={turns} root={root} />);
    act(() => openThreadFind("th", "needle"));

    const field = screen.getByRole("textbox", { name: "Find in thread" });
    expect(screen.getByText("1 of 3")).toBeTruthy();
    expect(rows.at(-1)).toBe(2);

    fireEvent.keyDown(field, { key: "Enter" });
    expect(screen.getByText("2 of 3")).toBeTruthy();
    expect(rows.at(-1)).toBe(250);

    fireEvent.keyDown(field, { key: "Enter" });
    expect(rows.at(-1)).toBe(300);
    expect(getThreadFind().revealedTool).toBe("call_9");

    fireEvent.keyDown(field, { key: "Enter", shiftKey: true });
    expect(screen.getByText("2 of 3")).toBeTruthy();
    expect(getThreadFind().revealedTool).toBeNull();

    // Wraps from the last match to the first.
    fireEvent.keyDown(field, { key: "Enter" });
    fireEvent.keyDown(field, { key: "Enter" });
    expect(screen.getByText("1 of 3")).toBeTruthy();
    root.remove();
  });

  it("reads out a search and a step, never a count that grew by itself (ADR-315)", async () => {
    const root = document.createElement("div");
    root.innerHTML = '<div class="q-stream"></div>';
    const view = render(<ThreadFindBar threadId="th" turns={turns} root={root} />);
    act(() => openThreadFind("th", "needle"));
    const status = screen.getByRole("status");
    expect(status.textContent).toBe("Match 1 of 3");

    let changes = 0;
    const observer = new MutationObserver((records) => {
      changes += records.length;
    });
    observer.observe(status, { childList: true, characterData: true, subtree: true });
    for (let index = 0; index < 5; index += 1) {
      const more = message(301, "needle ".repeat(index + 1));
      view.rerender(<ThreadFindBar threadId="th" turns={[...turns, more]} root={root} />);
    }
    await act(async () => undefined);
    expect(screen.getByText("1 of 8")).toBeTruthy();
    expect(changes).toBe(0);

    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    expect(status.textContent).toBe("Match 2 of 8");
    observer.disconnect();
  });

  it("leaves the reader where they scrolled while a reply streams", async () => {
    const rows = recordRows();
    const root = document.createElement("div");
    root.innerHTML =
      '<div class="q-stream"><div data-find-item="m2">the needle is here</div></div>';
    document.body.append(root);
    const view = render(<ThreadFindBar threadId="th" turns={turns} root={root} />);
    act(() => openThreadFind("th", "needle"));
    const field = screen.getByRole("textbox", { name: "Find in thread" });
    fireEvent.keyDown(field, { key: "Enter" });
    expect(rows.at(-1)).toBe(250);
    const moves = rows.length;

    // Each flush makes a new `turns`, here with one more match at its end.
    for (const text of ["a needle", "a needle, another needle"]) {
      view.rerender(
        <ThreadFindBar threadId="th" turns={[...turns, message(301, text)]} root={root} />,
      );
    }
    expect(screen.getByText("2 of 5")).toBeTruthy();
    expect(rows).toHaveLength(moves);

    // Older turns joined above: another number and row, the same match.
    view.rerender(
      <ThreadFindBar
        threadId="th"
        turns={[message(-2, "needle"), message(-1, "older"), ...turns]}
        root={root}
      />,
    );
    expect(screen.getByText("3 of 4")).toBeTruthy();
    expect(rows).toHaveLength(moves);
    // The next step goes on from there.
    fireEvent.keyDown(field, { key: "Enter" });
    expect(screen.getByText("4 of 4")).toBeTruthy();
    expect(rows.at(-1)).toBe(302);
    root.remove();
  });

  it("starts at the first match again for another query, and when opened again", () => {
    render(<ThreadFindBar threadId="th" turns={turns} root={null} />);
    act(() => openThreadFind("th", "needle"));
    const field = screen.getByRole("textbox", { name: "Find in thread" });
    fireEvent.keyDown(field, { key: "Enter" });
    expect(screen.getByText("2 of 3")).toBeTruthy();
    fireEvent.change(field, { target: { value: "the needle" } });
    expect(screen.getByText("1 of 2")).toBeTruthy();
    fireEvent.keyDown(field, { key: "Enter" });
    act(() => closeThreadFind());
    act(() => openThreadFind("th", "the needle"));
    expect(screen.getByText("1 of 2")).toBeTruthy();
  });

  it("starts over after a query that found nothing", () => {
    render(<ThreadFindBar threadId="th" turns={turns} root={null} />);
    act(() => openThreadFind("th", "needle"));
    const field = screen.getByRole("textbox", { name: "Find in thread" });
    fireEvent.keyDown(field, { key: "Enter" });
    fireEvent.keyDown(field, { key: "Enter" });
    expect(screen.getByText("3 of 3")).toBeTruthy();
    fireEvent.change(field, { target: { value: "needlez" } });
    expect(screen.getByText("No matches", { selector: ".q-find-count" })).toBeTruthy();
    fireEvent.change(field, { target: { value: "needle" } });
    expect(screen.getByText("1 of 3")).toBeTruthy();
  });

  it("steps on Cmd/Ctrl+G from the thread, and leaves it to a terminal", () => {
    const root = document.createElement("main");
    root.innerHTML =
      '<div class="q-stream"><button>row</button></div><div class="terminal-surface"><textarea></textarea></div>';
    document.body.append(root);
    render(<ThreadFindBar threadId="th" turns={turns} root={root} />);
    act(() => openThreadFind("th", "needle"));
    const row = root.querySelector("button") as HTMLElement;
    const press = (target: Element, shiftKey = false) =>
      fireEvent.keyDown(target, { key: "g", code: "KeyG", ctrlKey: true, shiftKey });
    // Taken: the browser's own find must not open.
    expect(press(row)).toBe(false);
    expect(screen.getByText("2 of 3")).toBeTruthy();
    press(document.body);
    expect(screen.getByText("3 of 3")).toBeTruthy();
    press(row, true);
    expect(screen.getByText("2 of 3")).toBeTruthy();
    expect(press(root.querySelector("textarea") as Element)).toBe(true);
    expect(screen.getByText("2 of 3")).toBeTruthy();
    act(() => closeThreadFind());
    expect(press(row)).toBe(true);
    root.remove();
  });

  it("selects the current match where the webview has no highlight API", async () => {
    // jsdom, like older WebKitGTK, has no CSS.highlights.
    expect((globalThis.CSS as unknown as { highlights?: unknown })?.highlights).toBeUndefined();
    const root = document.createElement("div");
    root.innerHTML =
      '<div class="q-stream"><div data-find-item="m2">the needle is here</div></div>';
    document.body.append(root);
    render(<ThreadFindBar threadId="th" turns={turns} root={root} />);
    act(() => openThreadFind("th", "needle"));

    await vi.waitFor(() => expect(window.getSelection()?.toString()).toBe("needle"));
    const selection = window.getSelection();
    expect(
      root.querySelector('[data-find-item="m2"]')?.contains(selection?.anchorNode ?? null),
    ).toBe(true);

    // Typing again puts the caret back in the field.
    const field = screen.getByRole("textbox", { name: "Find in thread" }) as HTMLInputElement;
    fireEvent.keyDown(field, { key: "n" });
    expect(field.selectionStart).toBe(field.value.length);
    root.remove();
    window.getSelection()?.removeAllRanges();
  });

  it("says when nothing matches and closes on Escape", () => {
    render(<ThreadFindBar threadId="th" turns={turns} root={null} />);
    act(() => openThreadFind("th", "absent"));
    expect(screen.getByText("No matches", { selector: ".q-find-count" })).toBeTruthy();
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Find in thread" }), { key: "Escape" });
    expect(getThreadFind().open).toBe(false);
    expect(screen.queryByRole("textbox", { name: "Find in thread" })).toBeNull();
  });

  it("stays closed for another thread", () => {
    render(<ThreadFindBar threadId="other" turns={turns} root={null} />);
    act(() => openThreadFind("th", "needle"));
    expect(screen.queryByRole("textbox", { name: "Find in thread" })).toBeNull();
  });

  it("gives the focus back to a field, and never to the button it came from", () => {
    render(
      <main>
        <section data-testid="card">
          <button type="button">Approve</button>
        </section>
        <input aria-label="words" />
        <ThreadFindBar threadId="th" turns={turns} root={null} />
      </main>,
    );
    const from = (element: HTMLElement) => {
      act(() => element.focus());
      act(() => openThreadFind("th", "absent"));
      fireEvent.click(screen.getByRole("button", { name: "Close find" }));
    };
    from(screen.getByRole("textbox", { name: "words" }));
    expect(document.activeElement).toBe(screen.getByRole("textbox", { name: "words" }));
    from(screen.getByRole("button", { name: "Approve" }));
    expect(document.activeElement).toBe(screen.getByTestId("card"));
  });
});
