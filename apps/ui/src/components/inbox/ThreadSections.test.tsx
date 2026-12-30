// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { installPopupStubs } from "@/test/popups";

// The daemon's registered projects, which the grouped inbox lists as folders.
const daemon = vi.hoisted(() => ({ projects: [] as unknown[] }));

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const client = {
    request: async (request: { type: string }) =>
      request.type === "list_projects"
        ? { type: "projects", projects: daemon.projects }
        : { type: "directories", listing: { home: null } },
  };
  return {
    ...actual,
    getClient: () => client,
    // Every project request names its computer (ADR-134).
    machineRef: (key?: string | null) => ({
      machine: key ?? actual.getState().focus ?? "local",
      client,
    }),
  };
});

vi.mock("@/features/harnesses/harnessStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/harnesses/harnessStore")>();
  return { ...actual, useHarnessVersions: () => undefined, useHarnesses: () => 0 };
});

import { loadProjects, rememberProject, resetProjectsForTests } from "@/features/projects/store";
import { reloadThreadSettings, setGroupByProject } from "@/features/threads/settings";
import type { HostSummary, ThreadSummary } from "@/gen";
import { projectKey } from "@/lib/grouping";
import {
  emptySlice,
  getState,
  navigate,
  noteComputerName,
  openThread,
  store,
} from "@/lib/store/appStore";
import { Sidebar } from "../shell/Sidebar";
import { PhoneInbox } from "./PhoneInbox";

const LATER = new Date(Date.now() + 3_600_000).toISOString();

function thread(id: string, title: string, patch: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: id,
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title,
    workspace_path: `/work/${patch.workspace_path ?? "api"}`,
    model: "claude-sonnet",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "done",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: new Date().toISOString(),
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    queued_count: 0,
    queue_revision: 0,
    steer: false,
    section: "active",
    working: false,
    created_at: new Date().toISOString(),
    ...patch,
  };
}

function seed(threads: ThreadSummary[]) {
  store.setState({
    ...getState(),
    loadingThreads: false,
    threadLifecycle: 2,
    hosts: {
      host_a: {
        host_id: "host_a",
        name: "atlas",
        platform: "linux",
        online: true,
        last_seen: new Date().toISOString(),
        harnesses: ["claude_code"],
        latency_ms: null,
        path: null,
        enabled: true,
      },
    },
    threads: Object.fromEntries(threads.map((item) => [item.thread_id, item])),
    ui: {
      ...getState().ui,
      route: { kind: "inbox" },
      selectedThreadId: null,
      query: "",
      layout: { ...getState().ui.layout, closedProjects: {} },
    },
  });
}

const EVERY_SECTION = [
  thread("t_pin", "Pinned work", { pinned: true, section: "pinned" }),
  thread("t_active", "Active work"),
  thread("t_busy", "Busy work", {
    working: true,
    section: "working",
    tab: "working",
    agent_state: "thinking",
  }),
  thread("t_nap", "Napping work", { snoozed_until: LATER, section: "snoozed" }),
  thread("t_old", "Settled work", {
    settled_override: "settled",
    settled_at: new Date().toISOString(),
    section: "settled",
    tab: "settled",
  }),
];

beforeAll(installPopupStubs);
beforeEach(() => {
  window.localStorage.clear();
  reloadThreadSettings();
});
afterEach(() => {
  cleanup();
  window.localStorage.clear();
  reloadThreadSettings();
});

const titles = () => screen.queryAllByRole("option").map((row) => row.textContent ?? "");

describe("the line for conversations that could not be read (ADR-302)", () => {
  const line = () => screen.queryByRole("button", { name: "1 conversation could not be read" });
  const count = (damagedThreads: number | null) =>
    act(() => store.setState({ ...getState(), damagedThreads }));
  afterEach(() => {
    vi.restoreAllMocks();
    count(null);
  });

  it("stands after the phone's list, in the room beside New thread", () => {
    seed(EVERY_SECTION);
    render(<PhoneInbox />);
    count(1);
    expect(line()?.parentElement?.className).toBe("q-ph-fab-gap");
    count(0);
    expect(line()).toBeNull();
  });

  it("stands at the end of the real sidebar's list when the threads fill it", () => {
    seed(EVERY_SECTION);
    render(<Sidebar />);
    count(1);
    expect(line()?.closest(".q-unreadable-end")?.parentElement?.className).toContain("q-side-list");
    count(0);
    expect(line()).toBeNull();
  });

  it("stands over the sidebar's folded sections while there is free room", () => {
    seed(EVERY_SECTION);
    render(<Sidebar />);
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      x: 0,
      y: 0,
      top: 0,
      left: 0,
      right: 200,
      bottom: 34,
      width: 200,
      height: 34,
    } as DOMRect);
    count(1);
    expect(line()?.parentElement?.className).toBe("q-unreadable-room");
    expect(line()?.parentElement?.nextElementSibling?.className).toBe("q-shelves");
  });

  it("waits for the list, whose skeleton has rows of its own", () => {
    seed([]);
    store.setState({ ...getState(), loadingThreads: true, lastSyncAt: null });
    render(<Sidebar />);
    count(1);
    expect(line()).toBeNull();
    act(() => seed(EVERY_SECTION));
    expect(line()).not.toBeNull();
  });
});

describe("the phone inbox's sections", () => {
  it("lists Pinned and Active, and folds Working, Snoozed and Settled away", () => {
    seed(EVERY_SECTION);
    render(<PhoneInbox />);
    const shown = titles();
    expect(shown.some((row) => row.includes("Pinned work"))).toBe(true);
    expect(shown.some((row) => row.includes("Active work"))).toBe(true);
    expect(shown.some((row) => row.includes("Busy work"))).toBe(false);
    expect(shown.some((row) => row.includes("Napping work"))).toBe(false);
    expect(shown.some((row) => row.includes("Settled work"))).toBe(false);
    for (const name of ["Working", "Snoozed", "Settled"]) {
      const heading = screen.getByRole("button", { name: new RegExp(`^${name}\\s*1`) });
      expect(heading.getAttribute("aria-expanded")).toBe("false");
    }
    // No more tabs.
    expect(screen.queryByRole("radiogroup")).toBeNull();
    expect(screen.queryByText("Done")).toBeNull();
  });

  it("opens a section and remembers it on this device", async () => {
    seed(EVERY_SECTION);
    render(<PhoneInbox />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /^Settled\s*1/ }));
    });
    expect(titles().some((row) => row.includes("Settled work"))).toBe(true);
    expect(window.localStorage.getItem("rein.threads")).toContain('"settled":true');
  });

  it("keeps the open thread visible in a closed section", () => {
    seed(EVERY_SECTION);
    store.setState({
      ...getState(),
      ui: {
        ...getState().ui,
        route: { kind: "thread", threadId: "t_old" },
        selectedThreadId: "t_old",
      },
    });
    render(<PhoneInbox />);
    expect(titles().some((row) => row.includes("Settled work"))).toBe(true);
  });

  it("reveals nothing in a closed section or folder once Back leaves the thread", async () => {
    seed(EVERY_SECTION);
    for (const id of ["t_busy", "t_nap", "t_old"]) {
      act(() => openThread(id));
      act(() => navigate({ kind: "inbox" }));
      // The selection still remembers the thread, but nothing is open.
      expect(getState().ui.selectedThreadId).toBe(id);
      render(<PhoneInbox />);
      const shown = titles();
      expect(shown.some((row) => row.includes("Busy work"))).toBe(false);
      expect(shown.some((row) => row.includes("Napping work"))).toBe(false);
      expect(shown.some((row) => row.includes("Settled work"))).toBe(false);
      cleanup();
    }

    // A closed project folder, likewise.
    setGroupByProject(true);
    const busy = EVERY_SECTION.find((item) => item.thread_id === "t_busy") as ThreadSummary;
    act(() => openThread("t_busy"));
    store.setState({
      ...getState(),
      ui: {
        ...getState().ui,
        layout: {
          ...getState().ui.layout,
          closedProjects: { [projectKey(busy)]: true },
        },
      },
    });
    render(<PhoneInbox />);
    expect(titles().some((row) => row.includes("Busy work"))).toBe(true);
    act(() => navigate({ kind: "inbox" }));
    expect(titles().some((row) => row.includes("Busy work"))).toBe(false);
  });

  it("names Settled even when it is empty, and hides empty Working and Snoozed", () => {
    seed([thread("t_active", "Active work")]);
    render(<PhoneInbox />);
    expect(screen.getByRole("button", { name: /^Settled\s*0/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Working/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Snoozed/ })).toBeNull();
  });

  it("groups Active threads into project folders when this device asks for it", () => {
    seed([
      ...EVERY_SECTION,
      thread("t_web", "Web work", { workspace_path: "/work/web" } as Partial<ThreadSummary>),
    ]);
    setGroupByProject(true);
    render(<PhoneInbox />);
    const folders = screen.getAllByRole("region", { name: /atlas/ });
    expect(folders.length).toBeGreaterThanOrEqual(2);
    // The Working section is off in this mode, so a working thread is in its folder.
    expect(screen.queryByRole("button", { name: /^Working/ })).toBeNull();
    const api = screen.getByRole("region", { name: /^api/ });
    expect(within(api).getByText("Busy work")).toBeTruthy();
    // Pinned stays above the folders, not inside one.
    expect(within(api).queryByText("Pinned work")).toBeNull();
    expect(titles().some((row) => row.includes("Pinned work"))).toBe(true);
  });

  it("names the computer's own folders after a rename and a reset, and keeps WSL's", () => {
    seed([
      thread("t_api", "Api work"),
      thread("t_wsl", "Linux work", { host: "host_wsl", workspace_path: "linux" }),
    ]);
    store.setState({
      ...getState(),
      localHostId: "host_a",
      focus: "local",
      elsewhere: {},
      machines: {
        local: { key: "local", name: "atlas", kind: "local", machineId: null, alwaysOn: null },
      },
      hosts: {
        ...getState().hosts,
        host_wsl: {
          ...(getState().hosts.host_a as HostSummary),
          host_id: "host_wsl",
          name: "Ubuntu",
        },
      },
    });
    setGroupByProject(true);
    const places = () => ({
      api: screen.getByRole("region", { name: /^api/ }).getAttribute("aria-label") ?? "",
      linux: screen.getByRole("region", { name: /^linux/ }).getAttribute("aria-label") ?? "",
    });
    for (const view of ["side", "phone"] as const) {
      const ui = render(view === "side" ? <Sidebar /> : <PhoneInbox />);
      expect(places().api).toContain("atlas");
      act(() => noteComputerName("local", "Studio"));
      expect(places().api).toContain("Studio");
      expect(places().api).not.toContain("atlas");
      // A WSL host on the same computer keeps its own name.
      expect(places().linux).toContain("Ubuntu");
      expect(places().linux).not.toContain("Studio");
      // Reset: the computer goes by its host's name again.
      act(() => noteComputerName("local", "atlas"));
      expect(places().api).toContain("atlas");
      expect(places().api).not.toContain("Studio");
      ui.unmount();
    }
  });

  it("keeps a registered project's folder and New thread here with no Active thread", async () => {
    daemon.projects = [
      {
        id: "proj_docs",
        host: "host_a",
        path: "/work/docs",
        name: "docs",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      },
    ];
    seed(EVERY_SECTION);
    store.setState({ ...getState(), localHostId: "host_a" });
    // The shell keeps every computer's projects loaded (ADR-134).
    await loadProjects();
    setGroupByProject(true);
    render(<PhoneInbox />);
    const docs = await screen.findByRole("region", { name: /^docs/ });
    const start = within(docs).getByRole("button", { name: "New thread in docs on atlas" });
    await act(async () => {
      fireEvent.click(start);
    });
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(getState().ui.newThreadPreset).toEqual({
      host: "host_a",
      workspace: "/work/docs",
      places: [{ machine: "local", host: "host_a", workspace: "/work/docs" }],
      project: "path:/work/docs",
      machine: "local",
    });
    daemon.projects = [];
    resetProjectsForTests();
  });
});

describe("the desktop sidebar's sections", () => {
  it("shows one list with the folding sections and no tabs", () => {
    seed(EVERY_SECTION);
    render(<Sidebar />);
    expect(screen.queryByRole("radiogroup")).toBeNull();
    expect(screen.getByRole("button", { name: /^Working\s*1/ })).toBeTruthy();
    // The flat list has no project section.
    expect(screen.queryByText("Projects")).toBeNull();
    // Rows outside a folder lead with their project.
    const active = screen.getByRole("option", { name: /Active work/ });
    expect(active.textContent).toContain("api");
  });

  it("reveals nothing in a closed section once the thread is closed", () => {
    seed(EVERY_SECTION);
    act(() => openThread("t_old"));
    render(<Sidebar />);
    expect(screen.queryByRole("option", { name: /Settled work/ })).not.toBeNull();
    act(() => navigate({ kind: "inbox" }));
    expect(getState().ui.selectedThreadId).toBe("t_old");
    expect(screen.queryByRole("option", { name: /Settled work/ })).toBeNull();
  });

  it("lists another computer's threads while the one in front has none (ADR-134)", () => {
    seed([]);
    const laptop = "machine:m_laptop";
    store.setState({
      ...getState(),
      focus: "local",
      machines: {
        local: { key: "local", name: "Mac", kind: "local", machineId: null, alwaysOn: null },
        [laptop]: {
          key: laptop,
          name: "Studio",
          kind: "account",
          machineId: "m_laptop",
          alwaysOn: null,
        },
      },
      elsewhere: {
        [laptop]: {
          ...emptySlice(),
          loadingThreads: false,
          threads: { t_far: thread("t_far", "Work on the studio") },
        },
      },
    });
    for (const groupByProject of [false, true]) {
      setGroupByProject(groupByProject);
      render(<Sidebar />);
      expect(screen.queryByText("No projects yet")).toBeNull();
      expect(screen.getByRole("option", { name: /Work on the studio/ })).toBeTruthy();
      cleanup();
    }
  });

  it("marks each computer's colour on its rows and folder headers while two are connected (ADR-150)", () => {
    seed([thread("t_here", "Work on the mac")]);
    const laptop = "machine:m_laptop";
    store.setState({
      ...getState(),
      focus: "local",
      machines: {
        local: {
          key: "local",
          name: "Mac",
          kind: "local",
          machineId: null,
          alwaysOn: null,
          color: "teal",
        },
        [laptop]: {
          key: laptop,
          name: "Studio",
          kind: "account",
          machineId: "m_laptop",
          alwaysOn: null,
          color: "violet",
        },
      },
      elsewhere: {
        [laptop]: {
          ...emptySlice(),
          loadingThreads: false,
          threads: { t_far: thread("t_far", "Work on the studio") },
        },
      },
    });
    const mark = (element: Element | null) =>
      element?.querySelector(".q-mc")?.getAttribute("data-color") ?? null;
    for (const groupByProject of [false, true]) {
      setGroupByProject(groupByProject);
      render(<Sidebar />);
      expect(mark(screen.getByRole("option", { name: /Work on the studio/ }))).toBe("violet");
      expect(mark(screen.getByRole("option", { name: /Work on the mac/ }))).toBe("teal");
      if (groupByProject) {
        // The folder is on both computers: one mark each, in its header.
        const marks = [...document.querySelectorAll(".q-pg-mcs .q-mc")].map((el) =>
          el.getAttribute("data-color"),
        );
        expect(marks.sort()).toEqual(["teal", "violet"]);
      }
      cleanup();
    }
    // With one computer connected, rows and folders carry no marks.
    store.setState({ ...getState(), elsewhere: {} });
    setGroupByProject(true);
    render(<Sidebar />);
    expect(document.querySelector(".q-mc")).toBeNull();
    cleanup();
    setGroupByProject(false);
  });

  it("shows a registered project no computer has a thread in, with every thread list empty (ADR-134)", async () => {
    seed([]);
    resetProjectsForTests();
    const laptop = "machine:m_laptop";
    store.setState({
      ...getState(),
      focus: "local",
      localHostId: "host_a",
      machines: {
        local: { key: "local", name: "Mac", kind: "local", machineId: null, alwaysOn: null },
        [laptop]: {
          key: laptop,
          name: "Studio",
          kind: "account",
          machineId: "m_laptop",
          alwaysOn: null,
        },
      },
      elsewhere: { [laptop]: { ...emptySlice(), loadingThreads: false } },
    });
    // The Mac has no projects; the studio has one and no threads.
    daemon.projects = [];
    await loadProjects();
    rememberProject(
      {
        id: "p_far",
        host: "host_far",
        path: "/Users/studio/far",
        name: "far",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      } as never,
      laptop,
    );
    // Grouping is off by default: the project still has its row, on both
    // the desktop and the phone, and no empty state stands in for it.
    for (const view of ["side", "phone"] as const) {
      render(view === "side" ? <Sidebar /> : <PhoneInbox />);
      expect(screen.queryByText("No projects yet")).toBeNull();
      const region = screen.getByRole("region", { name: /^far/ });
      expect(region).toBeTruthy();
      // Its toggle uses the stored collapse state, like every other folder.
      const toggle = within(region).getAllByRole("button", { expanded: true })[0];
      if (!toggle) throw new Error("no folder toggle");
      fireEvent.click(toggle);
      expect(toggle.getAttribute("aria-expanded")).toBe("false");
      fireEvent.click(toggle);
      expect(toggle.getAttribute("aria-expanded")).toBe("true");
      cleanup();
    }
    resetProjectsForTests();
  });

  it("keeps idle folders out of a populated flat inbox on desktop and phone", () => {
    seed(EVERY_SECTION);
    resetProjectsForTests();
    rememberProject(
      {
        id: "p_idle",
        host: "host_a",
        path: "/Users/you/idle",
        name: "idle",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      } as never,
      "local",
    );
    for (const view of [<Sidebar key="desktop" />, <PhoneInbox key="phone" />]) {
      render(view);
      expect(screen.getByText("Active work")).toBeTruthy();
      expect(screen.queryByText("idle")).toBeNull();
      expect(screen.queryByText("Projects")).toBeNull();
      cleanup();
    }
    resetProjectsForTests();
  });

  it("waits for every computer before saying there are no projects", async () => {
    seed([]);
    resetProjectsForTests();
    const laptop = "machine:m_laptop";
    store.setState({
      ...getState(),
      focus: "local",
      localHostId: "host_a",
      elsewhere: { [laptop]: { ...emptySlice(), loadingThreads: true } },
    });
    render(<Sidebar />);
    expect(screen.queryByText("No projects yet")).toBeNull();
    cleanup();
    store.setState({
      ...getState(),
      elsewhere: { [laptop]: { ...emptySlice(), loadingThreads: false } },
    });
    // Every thread list is in, but this computer's project list is not.
    render(<Sidebar />);
    expect(screen.queryByText("No projects yet")).toBeNull();
    await act(async () => {
      await loadProjects();
    });
    expect(screen.getByText("No projects yet")).toBeTruthy();
    resetProjectsForTests();
  });

  it("keeps folder actions without a separate Projects heading when grouped", () => {
    seed(EVERY_SECTION);
    setGroupByProject(true);
    render(<Sidebar />);
    expect(screen.queryByText("Projects")).toBeNull();
    expect(screen.getByRole("button", { name: "Add project" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Working/ })).toBeNull();
  });
});
