// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { installPopupStubs } from "@/test/popups";

/** How often each part the shell holds was drawn. */
const draws = vi.hoisted(() => new Map<string, number>());
const counted = vi.hoisted(() => (name: string) => () => {
  draws.set(name, (draws.get(name) ?? 0) + 1);
  return null;
});

vi.mock("@/components/shell/lazyPanes", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/components/shell/lazyPanes")>()),
  ThreadPane: counted("thread"),
  RightPanel: counted("panel"),
  UsagePage: counted("page"),
}));
vi.mock("@/components/shell/Sidebar", () => ({
  Sidebar: counted("sidebar"),
  SidebarRail: counted("rail"),
}));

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
import { getState, setUi, store } from "@/lib/store/appStore";
import { AppShell } from "./AppShell";

const thread = (id: string, patch: Partial<ThreadSummary> = {}) =>
  ({
    thread_id: id,
    parent_thread_id: null,
    host: "host_1",
    harness: "claude_code",
    title: id,
    workspace_path: "/src/rein",
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00Z",
    agent_state: "idle",
    section: "active",
    working: false,
    unread: false,
    needs_attention: false,
    ...patch,
  }) as ThreadSummary;

const initial = getState();

function show(route: Route): void {
  store.setState({
    ...initial,
    loadingThreads: false,
    threads: { open: thread("open"), other: thread("other") },
    ui: {
      ...initial.ui,
      route,
      selectedThreadId: "open",
      layout: { ...initial.ui.layout, view: "thread", sidebarOpen: true, panelOpen: true },
    },
  });
  render(<AppShell />);
}

beforeAll(installPopupStubs);
beforeEach(() => {
  draws.clear();
  vi.stubGlobal("innerWidth", 1600);
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  store.setState(initial);
});

describe("what the shell draws again (ADR-114)", () => {
  const change = (id: string) =>
    act(() => {
      const state = getState();
      const next = { ...(state.threads[id] as ThreadSummary), title: `${id}, renamed` };
      store.setState({ ...state, threads: { ...state.threads, [id]: next } });
    });

  it("is nothing for another thread's news, beside a thread or a page", () => {
    show({ kind: "thread", threadId: "open" });
    for (const part of ["sidebar", "thread", "panel"]) expect(draws.get(part)).toBeGreaterThan(0);
    draws.clear();
    change("other");
    expect([...draws]).toEqual([]);
    // The panel is given the open thread, so its own news does reach it.
    change("open");
    expect([...draws.keys()]).toEqual(["panel"]);
    cleanup();

    show({ kind: "placeholder", surface: "usage", path: "/usage" });
    expect(draws.get("page")).toBeGreaterThan(0);
    draws.clear();
    change("other");
    change("open");
    expect([...draws]).toEqual([]);
  });

  it("is no page when the palette opens", () => {
    show({ kind: "thread", threadId: "open" });
    draws.clear();
    act(() => setUi({ paletteOpen: true }));
    expect([...draws]).toEqual([]);
  });
});
