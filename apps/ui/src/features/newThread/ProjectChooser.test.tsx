// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, Project, ThreadSummary } from "@/gen";

const mock = vi.hoisted(() => ({
  state: {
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
  openNewThread: vi.fn(),
  openAddProject: vi.fn(),
  closeNewThreadChooser: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  connectedMachines: () => [],
  chooseNewThreadMachine: () => true,
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  openNewThread: mock.openNewThread,
  openAddProject: mock.openAddProject,
  closeNewThreadChooser: mock.closeNewThreadChooser,
}));

vi.mock("@/features/projects/store", async (importOriginal) => ({
  shortPath: (await importOriginal<typeof import("@/features/projects/store")>()).shortPath,
  useProjects: (selector: (value: unknown) => unknown) =>
    selector({ projects: mock.projects, home: "/home/me" }),
}));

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
  mock.openNewThread.mockReset();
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
    expect(mock.openNewThread).toHaveBeenCalledWith({
      host: "host_local",
      workspace: "/home/me/code/api",
    });
  });

  it("starts a chat from No project", () => {
    render(<ProjectChooser />);
    fireEvent.click(screen.getByText("No project"));
    expect(mock.openNewThread).toHaveBeenCalledWith({ host: "host_local", chat: true });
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
