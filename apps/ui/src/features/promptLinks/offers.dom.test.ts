// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import {
  closePromptLink,
  currentPromptLink,
  offerPromptLink,
  resetPromptLinksForTests,
  watchPromptLinks,
} from "./offers";

function prompt(): string | null {
  const reading = currentPromptLink()?.reading;
  return reading?.ok ? reading.link.prompt : null;
}

function shell(label: string, invoke: (command: string) => Promise<unknown>) {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    invoke,
    transformCallback: (callback: (message: { payload: null }) => void) => {
      ping = () => callback({ payload: null });
      return 1;
    },
    metadata: { currentWebview: { label } },
  };
}

let ping: () => void = () => undefined;

afterEach(() => {
  resetPromptLinksForTests();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  window.history.replaceState({}, "", "/");
});

describe("prompt link offers", () => {
  it("shows one at a time, in the order they came", () => {
    offerPromptLink("rein://new-thread?prompt=one");
    const first = currentPromptLink();
    offerPromptLink("rein://new-thread?prompt=two");
    expect(currentPromptLink()).toBe(first);
    closePromptLink(first);
    expect(prompt()).toBe("two");
    // Answering the first again does not close the second.
    closePromptLink(first);
    expect(prompt()).toBe("two");
  });

  it("keeps a bounded number and passes other links on", () => {
    expect(offerPromptLink("rein://pair?e=1&d=2&p=3")).toBe(false);
    expect(currentPromptLink()).toBeNull();
    for (let index = 0; index < 20; index += 1) {
      offerPromptLink(`rein://new-thread?prompt=${index}`);
    }
    let count = 0;
    while (currentPromptLink()) {
      closePromptLink();
      count += 1;
    }
    expect(count).toBe(5);
  });

  it("takes a browser page's link out of the address", () => {
    window.history.replaceState({}, "", "/t/th_1?mock=1#new-thread?prompt=Hello");
    const stop = watchPromptLinks();
    expect(prompt()).toBe("Hello");
    expect(window.location.hash).toBe("");
    expect(`${window.location.pathname}${window.location.search}`).toBe("/t/th_1?mock=1");
    stop();
  });

  it("asks the desktop shell for the link that started it, and for later ones", async () => {
    const waiting = [["rein://new-thread?prompt=cold"], ["rein://new-thread?prompt=warm"]];
    shell("main", async (command) => (command === "prompt_links_take" ? waiting.shift() : 1));
    const stop = watchPromptLinks();
    await vi.waitFor(() => expect(prompt()).toBe("cold"));
    ping();
    closePromptLink();
    await vi.waitFor(() => expect(prompt()).toBe("warm"));
    stop();
  });

  it("leaves links to the main window in a conversation's own window", () => {
    const invoke = vi.fn(async () => 1);
    shell("conversation-0011223344556677", invoke);
    watchPromptLinks()();
    expect(invoke).not.toHaveBeenCalled();
  });
});
