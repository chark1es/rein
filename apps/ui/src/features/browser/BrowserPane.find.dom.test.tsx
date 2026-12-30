// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/features/servers/serversStore", () => ({
  useFrontClient: () => ({ sameComputer: true }),
  useThreadServers: () => null,
  threadServers: () => null,
}));
vi.mock("./agentHost", () => ({ startAgentHost: () => undefined }));

import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { BrowserPane } from "./BrowserPane";
import type { BrowserBridge, BrowserCapabilities, TabEvent } from "./bridge";
import { setBrowserBridgeForTests } from "./controller";
import { addTab, type BrowserTab, EMPTY, patchTab, resetTabs, setTabs } from "./tabs";

await ensureNamespaces(PANE_NAMESPACES.browser);

const thread = { thread_id: "t1", host: "h1", harness: "claude" } as unknown as ThreadSummary;

/** A shell with one tab in front, and the chords it was last asked to take. */
function shell(capabilities: Partial<BrowserCapabilities> = { find: true }) {
  const listeners = new Set<(event: TabEvent) => void>();
  const state = { chords: {} as Record<string, boolean>, focused: [] as string[] };
  const nothing = async () => undefined;
  const bridge = {
    kind: "native",
    capabilities: async () => ({ supported: true, screenshots: true, ...capabilities }),
    layout: nothing,
    policy: nothing,
    close: nothing,
    closeAll: nothing,
    find: async () => true,
    focus: async (tab: string) => {
      state.focused.push(tab);
    },
    keys: async (chords: Record<string, boolean>) => {
      state.chords = chords;
    },
    listen: (listener: (event: TabEvent) => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  } as unknown as BrowserBridge;
  setBrowserBridgeForTests(bridge);
  return {
    state,
    press: (chord: string) =>
      act(async () => {
        for (const listener of [...listeners]) listener({ kind: "key", tab: "a", chord });
      }),
  };
}

const show = async (tab: Partial<BrowserTab> = {}) => {
  setTabs(
    addTab(EMPTY, {
      id: "a",
      threadId: "t1",
      owner: "person",
      url: "https://example.com/",
      loading: false,
      live: true,
      ...tab,
    }) ?? EMPTY,
  );
  await act(async () => {
    render(<BrowserPane thread={thread} />);
  });
};

const bar = () => screen.queryByRole("textbox", { name: "Find on page" });
const button = () => screen.queryByRole("button", { name: "Find on page" });

beforeEach(() => {
  installPopupStubs();
  resetTabs();
});
afterEach(() => {
  cleanup();
  setBrowserBridgeForTests(undefined);
});

describe("the Browser tab's find on page (ADR-271)", () => {
  it("opens from the page's keyboard, and gives it back on close", async () => {
    const { state, press } = shell();
    await show();
    expect(state.chords["mod+f"]).toBe(true);
    expect(state.chords["mod+g"]).toBeUndefined();
    await press("mod+f");
    expect(document.activeElement).toBe(bar());
    expect(state.chords["mod+g"]).toBe(false);
    await act(async () => screen.getByRole("button", { name: "Close find" }).click());
    expect(bar()).toBeNull();
    expect(state.focused).toEqual(["a"]);
    expect(state.chords["mod+g"]).toBeUndefined();
  });

  it("leaves a page alone while an agent uses it", async () => {
    const { state } = shell();
    await show({ owner: "agent", control: "person" });
    await act(async () => button()?.click());
    expect(bar()).toBeTruthy();
    await act(async () => setTabs((tabs) => patchTab(tabs, "a", { control: "agent" })));
    expect(bar()).toBeNull();
    expect(button()).toHaveProperty("disabled", true);
    expect(state.chords["mod+f"]).toBeUndefined();
    // Taking control does not bring the bar back by itself.
    await act(async () => setTabs((tabs) => patchTab(tabs, "a", { control: "person" })));
    expect(bar()).toBeNull();
  });

  it("offers nothing where the desktop app cannot search", async () => {
    const { state, press } = shell({});
    await show();
    expect(button()).toBeNull();
    expect(state.chords["mod+f"]).toBeUndefined();
    expect(state.chords["mod+l"]).toBe(true);
    await press("mod+f");
    expect(bar()).toBeNull();
  });
});

describe("the address bar and an input method", () => {
  it("keeps the words on its Escape, and does not navigate with its Enter", async () => {
    shell();
    await show();
    const address = screen.getByRole<HTMLInputElement>("textbox", { name: "Address" });
    act(() => address.focus());
    fireEvent.change(address, { target: { value: "にほん" } });
    fireEvent.keyDown(address, { key: "Escape", isComposing: true });
    fireEvent.keyDown(address, { key: "Escape", keyCode: 229 });
    expect(address.value).toBe("にほん");
    expect(document.activeElement).toBe(address);
    // The browser sends the form for an Enter nobody took.
    expect(fireEvent.keyDown(address, { key: "Enter", isComposing: true })).toBe(false);
    expect(fireEvent.keyDown(address, { key: "Enter", keyCode: 229 })).toBe(false);
    expect(fireEvent.keyDown(address, { key: "Enter", keyCode: 13 })).toBe(true);
    // Its own Escape still brings the page's address back.
    fireEvent.keyDown(address, { key: "Escape", keyCode: 27 });
    expect(address.value).toBe("https://example.com/");
  });
});
