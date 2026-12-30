// @vitest-environment jsdom
/** What is typed and recorded in a pane stays with the computer it was opened on (ADR-321). */
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { installPopupStubs } from "@/test/popups";

const nothing = vi.hoisted(() => () => null);
/** The recording a box holds ends as the box goes. */
const ended = vi.hoisted(() => vi.fn());

vi.mock("@/components/shell/lazyPanes", async (importOriginal) => {
  const { useEffect } = await import("react");
  const Box = ({ threadId }: { threadId?: string }) => {
    useEffect(() => ended, []);
    return <input aria-label={threadId ? "message" : "panel"} />;
  };
  return {
    ...(await importOriginal<typeof import("@/components/shell/lazyPanes")>()),
    ThreadPane: Box,
    RightPanel: () => <Box />,
  };
});
vi.mock("@/components/shell/Sidebar", () => ({ Sidebar: nothing, SidebarRail: nothing }));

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

import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";
import { getState, store } from "@/lib/store/appStore";
import { AppShell } from "./AppShell";

const thread = {
  thread_id: "t_1",
  parent_thread_id: null,
  host: "host_studio",
  harness: "claude_code",
  title: "Fix the parser",
  workspace_path: "/src/rein",
  pinned: false,
  snoozed_until: null,
  last_activity: "2026-01-01T00:00:00Z",
  agent_state: "idle",
  section: "active",
} as unknown as ThreadSummary;

const initial = getState();
const box = (name: string) => screen.getByRole<HTMLInputElement>("textbox", { name });

beforeAll(installPopupStubs);
beforeEach(() => {
  ended.mockClear();
  vi.stubGlobal("innerWidth", 1600);
  setKeptHosts({
    ofComputer: (machine: string | null) => machine,
    ofThread: () => null,
    front: () => getState().focus ?? "local",
  } as unknown as KeptHosts);
  store.setState({
    ...initial,
    focus: "machine:a",
    loadingThreads: false,
    threads: { t_1: thread },
    ui: {
      ...initial.ui,
      route: { kind: "thread", threadId: "t_1" },
      selectedThreadId: "t_1",
      layout: { ...initial.ui.layout, view: "thread", sidebarOpen: true, panelOpen: true },
    },
  });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  setKeptHosts(null);
  store.setState(initial);
});

describe("an open thread", () => {
  it("is mounted anew where another computer has a restored copy with the same id", () => {
    render(<AppShell />);
    for (const name of ["message", "panel"]) {
      fireEvent.change(box(name), { target: { value: "for the first computer" } });
    }
    // Its own news leaves it alone.
    act(() => store.setState({ ...getState(), threads: { t_1: { ...thread, title: "Renamed" } } }));
    expect(box("message").value).toBe("for the first computer");
    expect(ended).not.toHaveBeenCalled();

    act(() => store.setState({ ...getState(), focus: "machine:b" }));
    expect(box("message").value).toBe("");
    expect(box("panel").value).toBe("");
    expect(ended).toHaveBeenCalledTimes(2);
  });
});
