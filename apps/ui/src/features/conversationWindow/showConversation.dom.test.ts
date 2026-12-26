// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

const app = vi.hoisted(() => ({
  state: { focus: "local", elsewhere: {}, ui: { route: { kind: "inbox" } } } as {
    focus: string;
    elsewhere: Record<string, object>;
    ui: { route: { kind: string } };
  },
  listeners: new Set<() => void>(),
  openThread: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  getState: () => app.state,
  openThread: app.openThread,
  connectedMachines: (state: typeof app.state) => [state.focus, ...Object.keys(state.elsewhere)],
  store: {
    subscribe: (listener: () => void) => {
      app.listeners.add(listener);
      return () => app.listeners.delete(listener);
    },
  },
}));

import { startConversationWindow } from "./showConversation";

function set(patch: Partial<typeof app.state>): void {
  app.state = { ...app.state, ...patch };
  for (const listener of [...app.listeners]) listener();
}

function openedFor(conversation: string): void {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    metadata: { currentWebview: { label: "conversation-0011223344556677" } },
  };
  window.history.replaceState({}, "", `/?conversation=${encodeURIComponent(conversation)}`);
}

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  window.history.replaceState({}, "", "/");
  app.state = { focus: "local", elsewhere: {}, ui: { route: { kind: "inbox" } } };
  app.listeners.clear();
  app.openThread.mockClear();
});

describe("the conversation a window was opened for", () => {
  it("does nothing in the main window", () => {
    window.history.replaceState({}, "", "/?conversation=th_1");
    startConversationWindow();
    expect(app.openThread).not.toHaveBeenCalled();
    expect(app.listeners.size).toBe(0);
  });

  it("opens at once on the computer in front", () => {
    openedFor("th_1@@local");
    startConversationWindow();
    expect(app.openThread).toHaveBeenCalledWith("th_1");
  });

  it("waits for its computer, then opens once", () => {
    openedFor("th_1@@machine:m_2");
    startConversationWindow();
    set({});
    expect(app.openThread).not.toHaveBeenCalled();
    set({ elsewhere: { "machine:m_2": {} } });
    set({});
    expect(app.openThread.mock.calls).toEqual([["th_1@@machine:m_2"]]);
  });

  it("gives way to a thread the person opens meanwhile", () => {
    openedFor("th_1@@machine:m_2");
    startConversationWindow();
    set({ ui: { route: { kind: "thread" } } });
    set({ elsewhere: { "machine:m_2": {} } });
    expect(app.openThread).not.toHaveBeenCalled();
  });
});
