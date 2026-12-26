// @vitest-environment jsdom

/**
 * A window for one conversation draws that conversation or the way back to it,
 * whatever the store says: no draft, no IDE without a thread, no tab bar.
 */
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { installPopupStubs } from "@/test/popups";

vi.mock("@/components/shell/lazyPanes", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/components/shell/lazyPanes")>();
  return {
    ...actual,
    ConversationWindowAway: () => <div data-testid="away" />,
    IdePane: () => <div data-testid="ide" />,
    NewThreadView: () => <div data-testid="draft" />,
    ThreadPane: ({ threadId }: { threadId: string }) => <div data-testid="thread">{threadId}</div>,
  };
});

// No daemon: requests never answer, and event subscriptions are no-ops.
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const client = new Proxy(
    { request: () => new Promise(() => {}) },
    {
      get: (target, key) => (key in target ? target[key as keyof typeof target] : () => () => {}),
    },
  );
  return {
    ...actual,
    getClient: () => client,
    machineRef: (key?: string | null) => ({
      machine: key ?? actual.getState().focus ?? "local",
      client,
    }),
  };
});

import type { Route } from "@/lib/router";
import { getState, store } from "@/lib/store/appStore";
import { AppShell } from "./AppShell";

const initial = getState();

function open(route: Route, view: "thread" | "ide", newThreadOpen = false): void {
  (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
    metadata: { currentWebview: { label: "conversation-0011223344556677" } },
  };
  store.setState({
    ...initial,
    ui: {
      ...initial.ui,
      route,
      newThreadOpen,
      layout: { ...initial.ui.layout, view, panelOpen: false },
    },
  });
}

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  store.setState(initial);
});

describe("AppShell in a conversation's own window", () => {
  it("keeps the conversation when a draft is marked open", async () => {
    open({ kind: "thread", threadId: "t1" }, "thread", true);
    await act(async () => void render(<AppShell />));
    expect(screen.getByTestId("thread").textContent).toBe("t1");
    expect(screen.queryByTestId("draft")).toBeNull();
  });

  it("offers the way back on the inbox, never a draft", async () => {
    open({ kind: "inbox" }, "thread", true);
    await act(async () => void render(<AppShell />));
    expect(screen.getByTestId("away")).toBeTruthy();
    expect(screen.queryByTestId("draft")).toBeNull();
  });

  it("offers the way back on the IDE's own address, and keeps a thread's IDE view", async () => {
    open({ kind: "ide" }, "ide");
    await act(async () => void render(<AppShell />));
    expect(screen.getByTestId("away")).toBeTruthy();
    expect(screen.queryByTestId("ide")).toBeNull();
    await act(async () => open({ kind: "thread", threadId: "t1" }, "ide"));
    expect(screen.getByTestId("ide")).toBeTruthy();
    expect(screen.queryByTestId("away")).toBeNull();
  });
});
