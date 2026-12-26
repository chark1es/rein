// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const ran = vi.hoisted(() => [] as string[]);
vi.mock("@/hooks/use-keyboard-shortcuts", () => ({
  runCommand: (id: string) => {
    ran.push(id);
    return true;
  },
}));

import { applyRebind, COMMANDS, reloadKeybindings, resetAllBindings } from "@/lib/keybindings";
import type { BrowserBridge, TabEvent } from "./bridge";
import { actionOf, pageChords, useBrowserKeys } from "./browserKeys";
import { setBrowserBridgeForTests } from "./controller";

function shell() {
  const listeners = new Set<(event: TabEvent) => void>();
  const taken: Record<string, boolean>[] = [];
  const bridge = {
    kind: "native",
    closeAll: async () => undefined,
    keys: async (chords: Record<string, boolean>) => {
      taken.push(chords);
    },
    listen: (listener: (event: TabEvent) => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  } as unknown as BrowserBridge;
  const press = (chord: string) => {
    for (const listener of [...listeners]) listener({ kind: "key", tab: "a", chord });
  };
  return { bridge, taken, press };
}

beforeEach(() => {
  ran.length = 0;
  resetAllBindings();
});
afterEach(() => {
  cleanup();
  setBrowserBridgeForTests(undefined);
  resetAllBindings();
  reloadKeybindings();
});

describe("the chords taken from a page", () => {
  it("are the browser's own and a few of the app's, never one that edits or answers an agent", () => {
    const chords = pageChords();
    expect(chords).toMatchObject({ "mod+k": true, "mod+`": true, "mod+.": true, "mod+l": true });
    // A reload leaves the keyboard in the page.
    expect(chords["mod+r"]).toBe(false);
    for (const kept of ["c", "v", "x", "a", "z", "enter", "backspace", "b", "f"]) {
      expect(chords[`mod+${kept}`], kept).toBeUndefined();
    }
    // The shell holds at most this many.
    expect(Object.keys(chords).length).toBeLessThanOrEqual(64);
  });

  it("take find on page's keys only while they do something", () => {
    expect(pageChords("ready")["mod+f"]).toBe(true);
    expect(pageChords("ready")["mod+g"]).toBeUndefined();
    // The next match leaves the keyboard in the page.
    expect(pageChords("open")).toMatchObject({ "mod+g": false, "mod+shift+g": false });
    expect(actionOf("mod+f")).toBeNull();
    expect(actionOf("mod+f", "ready")).toEqual({ pane: "find" });
    expect(actionOf("mod+shift+g", "ready")).toBeNull();
    expect(actionOf("mod+shift+g", "open")).toEqual({ pane: "findPrevious" });
  });

  it("follow a rebind, but never onto a key a page needs", () => {
    expect(applyRebind("palette.toggle", "mod+shift+k")).toEqual({ ok: true });
    expect(pageChords()["mod+k"]).toBeUndefined();
    expect(pageChords()["mod+shift+k"]).toBe(true);
    expect(actionOf("mod+shift+k")).toEqual({ command: "palette.toggle" });
    expect(applyRebind("palette.toggle", "mod+c")).toEqual({ ok: true });
    expect(pageChords()["mod+c"]).toBeUndefined();
  });

  it("run nothing the list leaves out, whatever chord arrives", () => {
    expect(actionOf("mod+enter")).toBeNull();
    expect(actionOf("mod+backspace")).toBeNull();
    expect(actionOf("mod+shift+9")).toBeNull();
    // In a page the address bar comes before the app's own command.
    expect(COMMANDS.find((command) => command.binding === "mod+l")?.id).toBe("thread.reply");
    expect(actionOf("mod+l")).toEqual({ pane: "address" });
  });
});

describe("a Browser tab on screen", () => {
  it("runs what the shell took, and gives every key back when it goes", () => {
    const { bridge, taken, press } = shell();
    setBrowserBridgeForTests(bridge);
    const pane: string[] = [];
    const root = document.createElement("div");
    const input = root.appendChild(document.createElement("input"));
    document.body.appendChild(root);
    const view = renderHook(() => useBrowserKeys(true, root, (key) => pane.push(key)));
    expect(taken.at(-1)).toEqual(pageChords());
    press("mod+k");
    press("mod+w");
    press("mod+enter");
    expect(ran).toEqual(["palette.toggle"]);
    expect(pane).toEqual(["closeTab"]);
    // The same keys from the address bar, which this view sees itself.
    const key = new KeyboardEvent("keydown", {
      code: "KeyT",
      key: "t",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    });
    input.dispatchEvent(key);
    expect(key.defaultPrevented).toBe(true);
    expect(pane).toEqual(["closeTab", "newTab"]);
    act(() => {
      applyRebind("palette.toggle", "mod+shift+k");
    });
    expect(taken.at(-1)?.["mod+shift+k"]).toBe(true);
    view.unmount();
    expect(taken.at(-1)).toEqual({});
    press("mod+w");
    expect(pane).toHaveLength(2);
    root.remove();
  });
});
