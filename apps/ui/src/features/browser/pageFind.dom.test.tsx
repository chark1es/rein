// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { ensureNamespaces } from "@/lib/i18n";
import type { BrowserBridge, TabEvent } from "./bridge";
import { PageFindBar, type PageFindHandle } from "./PageFindBar";

await ensureNamespaces(PANE_NAMESPACES.browser);

type Ask = { text: string; back: boolean; fresh: boolean };

/** A shell whose answers each test gives itself. */
function shell() {
  const listeners = new Set<(event: TabEvent) => void>();
  const asked: Ask[] = [];
  const answers: { resolve: (found: boolean | null) => void; reject: (error: unknown) => void }[] =
    [];
  const bridge = {
    find: (_tab: string, text: string, options: { back: boolean; fresh: boolean }) => {
      asked.push({ text, ...options });
      return new Promise<boolean | null>((resolve, reject) => answers.push({ resolve, reject }));
    },
    listen: (listener: (event: TabEvent) => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  } as unknown as BrowserBridge;
  return {
    bridge,
    asked,
    listeners,
    answer: (found: boolean | null) => act(async () => answers.shift()?.resolve(found)),
    fail: () => act(async () => answers.shift()?.reject("the tab closed")),
    emit: (event: TabEvent) =>
      act(async () => {
        for (const listener of [...listeners]) listener(event);
      }),
  };
}

function open(bridge: BrowserBridge) {
  const handle = createRef<PageFindHandle>();
  const onClose = vi.fn();
  const view = render(<PageFindBar bridge={bridge} tabId="a" handle={handle} onClose={onClose} />);
  return { handle, onClose, view, input: screen.getByRole("textbox", { name: "Find on page" }) };
}

const type = (input: HTMLElement, value: string) =>
  act(async () => {
    fireEvent.change(input, { target: { value } });
  });
const press = (input: HTMLElement, key: string, shiftKey = false) =>
  act(async () => {
    fireEvent.keyDown(input, { key, shiftKey });
  });

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("find on page (ADR-271)", () => {
  it("starts a search for each new text and steps through the same one", async () => {
    const { bridge, asked, answer } = shell();
    const { input, handle } = open(bridge);
    expect(document.activeElement).toBe(input);
    await type(input, "log");
    await answer(true);
    await press(input, "Enter");
    await answer(true);
    await press(input, "Enter", true);
    await answer(true);
    // ⌘G, which the shell takes from the page.
    await act(async () => handle.current?.step(false));
    await answer(true);
    expect(asked).toEqual([
      { text: "log", back: false, fresh: true },
      { text: "log", back: false, fresh: false },
      { text: "log", back: true, fresh: false },
      { text: "log", back: false, fresh: false },
    ]);
    expect(screen.queryByText("No matches")).toBeNull();
  });

  it("asks a slow page one thing at a time, and only the newest", async () => {
    const { bridge, asked, answer } = shell();
    const { input } = open(bridge);
    await type(input, "a");
    await type(input, "ab");
    await type(input, "abc");
    expect(asked).toHaveLength(1);
    // The answer for "a" says nothing about "abc".
    await answer(false);
    expect(screen.queryByText("No matches")).toBeNull();
    expect(asked.map((ask) => ask.text)).toEqual(["a", "abc"]);
    await answer(false);
    expect(screen.getByText("No matches")).toBeTruthy();
  });

  it("shows the webview's own count, and no matches only once it settled", async () => {
    const { bridge, answer, emit } = shell();
    const { input } = open(bridge);
    await type(input, "log");
    await answer(null);
    await emit({ kind: "found", tab: "a", current: null, total: 0 });
    expect(screen.queryByText("No matches")).toBeNull();
    await emit({ kind: "found", tab: "a", current: 2, total: 7 });
    await emit({ kind: "found", tab: "b", current: 1, total: 1 });
    await act(async () => vi.advanceTimersByTime(1000));
    expect(screen.getByText("2 of 7")).toBeTruthy();
    await emit({ kind: "found", tab: "a", current: null, total: 0 });
    await act(async () => vi.advanceTimersByTime(1000));
    expect(screen.getByText("No matches")).toBeTruthy();
  });

  it("starts over on another page, and after a failure", async () => {
    const { bridge, asked, answer, fail, emit } = shell();
    const { input } = open(bridge);
    await type(input, "log");
    await answer(false);
    await emit({ kind: "loading", tab: "a", url: "https://example.com/" });
    expect(screen.queryByText("No matches")).toBeNull();
    await press(input, "Enter");
    await fail();
    await press(input, "Enter");
    await answer(true);
    expect(asked.map((ask) => ask.fresh)).toEqual([true, true, true]);
  });

  it("searches a page again once it is there, for a text asked while it loaded", async () => {
    const { bridge, asked, answer, emit } = shell();
    const { input } = open(bridge);
    await emit({ kind: "loading", tab: "a", url: "https://example.com/" });
    await type(input, "log");
    // Windows only says that it began; the count comes as an event of its own.
    await answer(null);
    await emit({ kind: "loaded", tab: "a", url: "https://example.com/" } as TabEvent);
    expect(asked).toEqual([
      { text: "log", back: false, fresh: true },
      { text: "log", back: false, fresh: true },
    ]);
    await answer(null);
    await emit({ kind: "found", tab: "a", current: 1, total: 3 });
    expect(screen.getByText("1 of 3")).toBeTruthy();
    // With an empty bar a page loads undisturbed.
    await type(input, "");
    await answer(null);
    await emit({ kind: "loaded", tab: "a", url: "https://example.com/" } as TabEvent);
    expect(asked).toHaveLength(3);
  });

  it("ends the search when the text or the bar goes, and only if there was one", async () => {
    const first = shell();
    const { input, onClose, view } = open(first.bridge);
    await type(input, "log");
    await first.answer(true);
    await type(input, "");
    await first.answer(null);
    expect(first.asked.at(-1)).toMatchObject({ text: "" });
    await type(input, "log");
    await first.answer(true);
    await press(input, "Escape");
    expect(onClose).toHaveBeenCalledOnce();
    view.unmount();
    expect(first.asked.at(-1)).toMatchObject({ text: "" });
    expect(first.asked).toHaveLength(4);
    expect(first.listeners.size).toBe(0);

    const second = shell();
    open(second.bridge).view.unmount();
    expect(second.asked).toEqual([]);
  });

  it("leaves Enter to an input method that is composing", async () => {
    const { bridge, asked, answer } = shell();
    const { input } = open(bridge);
    await type(input, "に");
    await answer(true);
    await act(async () => {
      fireEvent.keyDown(input, { key: "Enter", isComposing: true });
    });
    expect(asked).toHaveLength(1);
  });
});
