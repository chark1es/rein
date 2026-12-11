// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, Project, ThreadSummary } from "@/gen";

type Slice = {
  hosts: Record<string, HostSummary>;
  localHostId: string | null;
  threads: Record<string, ThreadSummary>;
};

const mock = vi.hoisted(() => ({
  state: {
    focus: null as string | null,
    elsewhere: {} as Record<string, Slice>,
    machines: {} as Record<string, { name: string }>,
    hosts: {} as Record<string, HostSummary>,
    localHostId: "host_local" as string | null,
    threads: {} as Record<string, ThreadSummary>,
    ui: {
      newThreadChooserOpen: true,
      addProjectOpen: false,
      route: { kind: "inbox" } as { kind: string; threadId?: string },
    },
  },
  projects: [] as Project[],
  /** Each other computer's registered projects. */
  elsewhereProjects: {} as Record<string, Project[]>,
  openNewThread: vi.fn(),
  openNewThreadOn: vi.fn(),
  openNewChat: vi.fn(),
  openAddProject: vi.fn(),
  closeNewThreadChooser: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  connectedMachines: (state: typeof mock.state) =>
    state.focus === null ? [] : [state.focus, ...Object.keys(state.elsewhere)],
  sliceFor: (key: string | null, state: typeof mock.state) =>
    key === null || key === state.focus ? state : state.elsewhere[key],
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  openNewThread: mock.openNewThread,
  openNewThreadOn: mock.openNewThreadOn,
  openNewChat: mock.openNewChat,
  openAddProject: mock.openAddProject,
  closeNewThreadChooser: mock.closeNewThreadChooser,
}));

vi.mock("@/hooks/use-inbox-input", async () => {
  const { mergedRows } = await import("@/lib/store/machines");
  return {
    machineName: (key: string, name: string | undefined) => name ?? key,
    useInboxInput: () => mergedRows(mock.state),
  };
});

vi.mock("@/features/projects/store", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/features/projects/store")>();
  const lists = () => ({
    [mock.state.focus ?? "local"]: {
      projects: mock.projects,
      loaded: true,
      failed: false,
      host: "host_local",
      home: "/home/me",
    },
    ...Object.fromEntries(
      Object.entries(mock.elsewhereProjects).map(([key, projects]) => [
        key,
        { projects, loaded: true, failed: false, host: "host_local", home: "/home/me" },
      ]),
    ),
  });
  return {
    placesOf: real.placesOf,
    shortPath: real.shortPath,
    useProjects: (selector: (value: unknown) => unknown) =>
      selector({ projects: mock.projects, home: "/home/me", byMachine: lists() }),
    useProjectGroups: (visible: ThreadSummary[], all: ThreadSummary[], enabled: boolean) =>
      enabled
        ? real.sidebarProjects({
            visible,
            all,
            placed: real.placedProjects(lists(), [
              mock.state.focus ?? "local",
              ...Object.keys(mock.state.elsewhere),
            ]),
            front: mock.state.focus,
            prefs: { projectSort: "activity", threadSort: "activity", order: [] },
          })
        : [],
  };
});

import { clearPendingAdd, markAdded, pendingAdd } from "./continueAfterAdd";
import { ProjectChooser } from "./ProjectChooser";

function host(hostId: string, name: string): HostSummary {
  return {
    host_id: hostId,
    name,
    platform: "linux",
    online: true,
    last_seen: "2026-01-01T00:00:00.000Z",
    harnesses: ["claude_code"],
    latency_ms: null,
    path: null,
    enabled: true,
  };
}

function project(id: string, path: string): Project {
  return {
    id,
    host: "host_local",
    path,
    name: path.split("/").at(-1) ?? path,
    created_at: "2026-11-01T00:00:00Z",
    git: true,
  };
}

function options(): string[] {
  return screen.getAllByRole("option").map((option) => option.textContent ?? "");
}

beforeEach(() => {
  cleanup();
  mock.state.hosts = { host_local: host("host_local", "atlas") };
  mock.state.localHostId = "host_local";
  mock.state.threads = {};
  mock.state.ui.newThreadChooserOpen = true;
  mock.state.ui.addProjectOpen = false;
  mock.projects = [project("p_api", "/home/me/code/api"), project("p_web", "/home/me/code/web")];
  mock.state.focus = null;
  mock.state.elsewhere = {};
  mock.state.machines = {};
  mock.elsewhereProjects = {};
  mock.openNewThread.mockReset();
  mock.openNewThreadOn.mockReset();
  mock.openNewChat.mockReset();
  mock.openAddProject.mockReset();
  mock.closeNewThreadChooser.mockReset();
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  Element.prototype.scrollIntoView = vi.fn();
});

afterEach(() => {
  cleanup();
  clearPendingAdd();
});

describe("new thread chooser", () => {
  it("lists the projects with No project and Add project", () => {
    render(<ProjectChooser />);
    expect(options()).toEqual([
      expect.stringContaining("api"),
      expect.stringContaining("No project"),
      expect.stringContaining("web"),
      expect.stringContaining("Add project…"),
    ]);
    expect(screen.getByText("~/code/api")).toBeTruthy();
  });

  it("starts in the highlighted (most recent) project on Enter", () => {
    render(<ProjectChooser />);
    const input = screen.getByRole("combobox");
    fireEvent.keyDown(input, { key: "Home" });
    expect(document.querySelector("[data-highlighted]")?.textContent).toContain("api");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(mock.openNewThreadOn).toHaveBeenCalledWith(
      { machine: "local", host: "host_local", workspace: "/home/me/code/api" },
      {
        places: [{ machine: "local", host: "host_local", workspace: "/home/me/code/api" }],
        project: "path:~/code/api",
      },
    );
  });

  it("starts a chat from No project", () => {
    render(<ProjectChooser />);
    fireEvent.click(screen.getByText("No project"));
    expect(mock.openNewChat).toHaveBeenCalled();
  });

  it("lists every connected computer's projects, each naming its computer (ADR-134)", () => {
    // This computer has nothing; the studio has the same repository and one more.
    mock.state.focus = "local";
    mock.state.machines = { local: { name: "Mac" }, "machine:m2": { name: "Studio" } };
    mock.projects = [{ ...project("p_api", "/Users/me/code/api"), repo: "github.com/acme/api" }];
    mock.state.elsewhere = {
      "machine:m2": {
        hosts: { host_local: host("host_local", "studio") },
        localHostId: "host_local",
        threads: {},
      },
    };
    mock.elsewhereProjects = {
      "machine:m2": [
        { ...project("p_api2", "/home/me/src/api"), repo: "github.com/acme/api" },
        project("p_tool", "/home/me/code/tool"),
      ],
    };
    render(<ProjectChooser />);
    expect(screen.getByText("~/code/api on Mac")).toBeTruthy();
    expect(screen.getByText("~/src/api on Studio")).toBeTruthy();
    expect(screen.getByText("~/code/tool on Studio")).toBeTruthy();
    fireEvent.click(screen.getByText("~/src/api on Studio"));
    // It starts on the studio, and the draft can move to the Mac's checkout.
    expect(mock.openNewThreadOn).toHaveBeenCalledWith(
      { machine: "machine:m2", host: "host_local", workspace: "/home/me/src/api" },
      {
        places: expect.arrayContaining([
          { machine: "local", host: "host_local", workspace: "/Users/me/code/api" },
          { machine: "machine:m2", host: "host_local", workspace: "/home/me/src/api" },
        ]),
        project: "repo:github.com/acme/api",
      },
    );
    expect(mock.openNewThread).not.toHaveBeenCalled();
  });

  it("filters as you type", () => {
    render(<ProjectChooser />);
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "web" } });
    expect(options()).toEqual([expect.stringContaining("web")]);
  });

  it("closes on Escape", () => {
    render(<ProjectChooser />);
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Escape" });
    expect(mock.closeNewThreadChooser).toHaveBeenCalled();
  });

  it("continues into a new thread once Add project adds one", () => {
    const view = render(<ProjectChooser />);
    fireEvent.click(screen.getByText("Add project…"));
    expect(mock.closeNewThreadChooser).toHaveBeenCalled();
    expect(mock.openAddProject).toHaveBeenCalled();

    mock.state.ui.newThreadChooserOpen = false;
    mock.state.ui.addProjectOpen = true;
    view.rerender(<ProjectChooser />);
    expect(mock.openNewThread).not.toHaveBeenCalled();

    // The add names its project (the clone it finished, or the folder the
    // daemon returned), and the dialog closes.
    const added = project("p_new", "/home/me/rein/widget");
    markAdded(added);
    mock.state.ui.addProjectOpen = false;
    view.rerender(<ProjectChooser />);
    expect(mock.openNewThread).toHaveBeenCalledWith({
      host: "host_local",
      workspace: "/home/me/rein/widget",
    });
    expect(pendingAdd()).toBeNull();
  });

  it("never opens a project another device added while Add project was open", () => {
    const view = render(<ProjectChooser />);
    fireEvent.click(screen.getByText("Add project…"));
    mock.state.ui.addProjectOpen = true;
    view.rerender(<ProjectChooser />);
    // Another device adds a project; the list gains it, last.
    mock.projects = [...mock.projects, project("p_other", "/home/me/elsewhere")];
    view.rerender(<ProjectChooser />);
    mock.state.ui.addProjectOpen = false;
    view.rerender(<ProjectChooser />);
    expect(mock.openNewThread).not.toHaveBeenCalled();
    expect(pendingAdd()).toBeNull();
  });
});
