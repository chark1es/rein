// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import {
  canOpenConversationWindow,
  isConversationWindow,
  nameConversationWindow,
  openConversationWindow,
  windowConversation,
} from "./conversationWindow";
import { listenOnShell } from "./tauri";
import { chromeKind } from "./windowChrome";

function shell(label: string) {
  const invoke = vi.fn(async (_command: string, _args?: Record<string, unknown>) => 1);
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    invoke,
    transformCallback: () => 7,
    metadata: { currentWebview: { label } },
  };
  return invoke;
}

const desktop = { shell: "desktop", platform: "Win32", userAgent: "Windows" } as const;

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  window.history.replaceState({}, "", "/");
});

describe("a conversation's own window", () => {
  it("is known by the label the shell gave it, never by its address", () => {
    window.history.replaceState({}, "", "/?conversation=th_1%40%40local");
    expect(isConversationWindow()).toBe(false);
    expect(windowConversation()).toBeNull();
    shell("main");
    expect(isConversationWindow()).toBe(false);
    shell("conversation-0011223344556677");
    expect(isConversationWindow()).toBe(true);
    expect(windowConversation()).toBe("th_1@@local");
  });

  it("keeps the system's title bar", () => {
    shell("main");
    expect(chromeKind(desktop)).toBe("controls");
    shell("conversation-0011223344556677");
    expect(chromeKind(desktop)).toBeNull();
  });

  it("listens as itself, so the main window's events stay there", async () => {
    const own = shell("conversation-0011223344556677");
    await listenOnShell("rein://deep-link", () => undefined);
    expect(own).toHaveBeenCalledWith("plugin:event|listen", {
      event: "rein://deep-link",
      target: { kind: "AnyLabel", label: "conversation-0011223344556677" },
      handler: 7,
    });
    const main = shell("main");
    await listenOnShell("rein://deep-link", () => undefined);
    expect(main.mock.calls[0]?.[1]?.target).toEqual({ kind: "Any" });
  });

  it("is opened and named through the shell, and only there", async () => {
    expect(canOpenConversationWindow()).toBe(false);
    await expect(openConversationWindow("th_1@@local", "Fix")).rejects.toThrow();
    const main = shell("main");
    expect(canOpenConversationWindow()).toBe(true);
    await openConversationWindow("th_1@@local", "Fix");
    expect(main).toHaveBeenCalledWith("conversation_window_open", {
      thread: "th_1@@local",
      title: "Fix",
    });
    // The main window keeps its own name.
    main.mockClear();
    nameConversationWindow("Fix");
    expect(main).not.toHaveBeenCalled();
    const own = shell("conversation-0011223344556677");
    nameConversationWindow("Fix");
    expect(own).toHaveBeenCalledWith("conversation_window_title", { title: "Fix" });
  });
});
