// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, Project } from "@/gen";

const mock = vi.hoisted(() => ({
  state: {
    hosts: {} as Record<string, HostSummary>,
    localHostId: "host_local" as string | null,
    ui: {
      newThreadOpen: false,
      newThreadChooserOpen: false,
      paletteOpen: false,
      route: { kind: "inbox" },
    },
  },
  projects: [] as Project[],
  projectsLoaded: true,
  projectsFailed: false,
  listedHost: "host_local" as string | null,
  openNewThread: vi.fn(),
  navigate: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  openNewThread: mock.openNewThread,
  navigate: mock.navigate,
}));

vi.mock("@/features/projects/store", () => ({
  useProjects: (selector: (value: unknown) => unknown) =>
    selector({
      projects: mock.projects,
      loaded: mock.projectsLoaded,
      failed: mock.projectsFailed,
      listedHost: mock.listedHost,
    }),
}));

import { setLocalePreference } from "@/lib/i18n";
import { type KeptHosts, newThreadHost, setKeptHosts } from "@/lib/keptHost";
import { homeDraftTarget, InboxStart } from "./InboxStart";
import { writeHomeTarget } from "./prefs";

function host(hostId: string, name: string, online = true): HostSummary {
  return {
    host_id: hostId,
    name,
    platform: "linux",
    online,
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

beforeEach(() => {
  window.localStorage.clear();
  mock.state.hosts = { host_local: host("host_local", "atlas") };
  mock.state.localHostId = "host_local";
  mock.state.ui = {
    newThreadOpen: false,
    newThreadChooserOpen: false,
    paletteOpen: false,
    route: { kind: "inbox" },
  };
  mock.projects = [project("p_api", "/home/me/code/api")];
  mock.projectsLoaded = true;
  mock.projectsFailed = false;
  mock.listedHost = "host_local";
  mock.openNewThread.mockReset();
  mock.navigate.mockReset();
});

afterEach(async () => {
  cleanup();
  setKeptHosts(null);
  await act(() => setLocalePreference("system"));
});

describe("home draft target", () => {
  it("opens a chat when nothing was saved", () => {
    expect(homeDraftTarget(null, "host_local", [], "loaded")).toEqual({
      host: "host_local",
      chat: true,
      auto: true,
    });
  });

  it("reopens the last project while it is still registered on the host", () => {
    const projects = [project("p_api", "/home/me/code/api")];
    expect(
      homeDraftTarget({ workspace: "/home/me/code/api/" }, "host_local", projects, "loaded"),
    ).toEqual({ host: "host_local", workspace: "/home/me/code/api", auto: true });
    // A removed project, or one on another host, falls back to a chat.
    expect(
      homeDraftTarget({ workspace: "/home/me/code/gone" }, "host_local", projects, "loaded"),
    ).toEqual({ host: "host_local", chat: true, auto: true });
    expect(
      homeDraftTarget({ workspace: "/home/me/code/api" }, "host_other", projects, "loaded"),
    ).toEqual({ host: "host_other", chat: true, auto: true });
  });

  it("keeps a project saved on this host when the project list could not be read", () => {
    const saved = { workspace: "/home/me/code/api", host: "host_local" };
    expect(homeDraftTarget(saved, "host_local", [], "failed")).toEqual({
      host: "host_local",
      workspace: "/home/me/code/api",
      auto: true,
    });
    // Another daemon's path means nothing here.
    expect(homeDraftTarget(saved, "host_other", [], "failed")).toEqual({
      host: "host_other",
      chat: true,
      auto: true,
    });
  });

  it("trusts a bare host name of an older build only with a list that has the project", () => {
    setKeptHosts({
      ofComputer: () => "machine:m_home",
      front: () => "machine:m_home",
      remember: () => undefined,
    } as unknown as KeptHosts);
    const workspace = "/home/me/code/api";
    const old = { workspace, host: "host_local" };
    // It can be of an earlier account's computer, which had the same name.
    expect(homeDraftTarget(old, "host_local", [], "failed")).toEqual({
      host: "host_local",
      chat: true,
      auto: true,
    });
    const here = { host: "host_local", workspace, auto: true };
    expect(homeDraftTarget(old, "host_local", [project("p", workspace)], "loaded")).toEqual(here);
    const own = { workspace, host: newThreadHost("host_local") };
    expect(own.host).not.toBe("host_local");
    expect(homeDraftTarget(own, "host_local", [], "failed")).toEqual(here);
  });

  it("never matches a project saved on another host, even at the same path", () => {
    const saved = { workspace: "/home/me/code/api", host: "host_before" };
    const projects = [project("p_api", "/home/me/code/api")];
    expect(homeDraftTarget(saved, "host_local", projects, "loaded")).toEqual({
      host: "host_local",
      chat: true,
      auto: true,
    });
  });

  it("waits for the project list before choosing a saved project", () => {
    expect(
      homeDraftTarget({ workspace: "/home/me/code/api" }, "host_local", [], "loading"),
    ).toBeNull();
    expect(homeDraftTarget({ chat: true }, "host_local", [], "loading")).toEqual({
      host: "host_local",
      chat: true,
      auto: true,
    });
  });
});

describe("inbox start screen", () => {
  it("opens the draft straight away, as T3 Code's home does", () => {
    render(<InboxStart />);
    expect(mock.openNewThread).toHaveBeenCalledWith({ host: "host_local", chat: true, auto: true });
    // Nothing of its own: the draft is the view.
    expect(screen.queryByRole("heading")).toBeNull();
  });

  it("reopens the project last drafted in", () => {
    writeHomeTarget({ workspace: "/home/me/code/api" });
    render(<InboxStart />);
    expect(mock.openNewThread).toHaveBeenCalledWith({
      host: "host_local",
      workspace: "/home/me/code/api",
      auto: true,
    });
  });

  it("waits for this host's own project list after a daemon switch", () => {
    writeHomeTarget({ workspace: "/home/me/code/api", host: "host_local" });
    // The list on hand is the previous daemon's.
    mock.listedHost = "host_before";
    render(<InboxStart />);
    expect(mock.openNewThread).not.toHaveBeenCalled();
  });

  it("leaves an open chooser or draft alone", () => {
    mock.state.ui = { ...mock.state.ui, newThreadChooserOpen: true };
    render(<InboxStart />);
    expect(mock.openNewThread).not.toHaveBeenCalled();
  });

  it("leaves the palette open, and opens nothing off the start screen", () => {
    mock.state.ui = { ...mock.state.ui, paletteOpen: true };
    const { unmount } = render(<InboxStart />);
    expect(mock.openNewThread).not.toHaveBeenCalled();
    unmount();
    // An unknown address falls back to this view; it is not the home draft.
    mock.state.ui = {
      ...mock.state.ui,
      paletteOpen: false,
      route: { kind: "placeholder" },
    };
    render(<InboxStart />);
    expect(mock.openNewThread).not.toHaveBeenCalled();
    // Not a blank pane: the way back to the start screen.
    fireEvent.click(screen.getByRole("button", { name: "Back to start" }));
    expect(mock.navigate).toHaveBeenCalledWith({ kind: "inbox" }, { replace: true });
  });

  it("shows the question while the saved project's list loads", () => {
    writeHomeTarget({ workspace: "/home/me/code/api" });
    mock.projectsLoaded = false;
    render(<InboxStart />);
    expect(mock.openNewThread).not.toHaveBeenCalled();
    expect(screen.getByRole("heading", { name: "What should we work on?" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Pair a device" })).toBeNull();
  });

  it("asks the question and says how to pair when no host is online", () => {
    mock.state.hosts = { host_local: host("host_local", "atlas", false) };
    render(<InboxStart />);
    expect(mock.openNewThread).not.toHaveBeenCalled();
    expect(screen.getByRole("heading", { name: "What should we work on?" })).toBeTruthy();
    expect(screen.getByText("rein host").className).toContain("q-mono");
    fireEvent.click(screen.getByRole("button", { name: "Pair a device" }));
    expect(mock.navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/devices",
    });
  });

  it("switches language in place", async () => {
    mock.state.hosts = {};
    render(<InboxStart />);
    await act(() => setLocalePreference("es"));
    expect(screen.getByRole("heading", { name: "¿En qué trabajamos?" })).toBeTruthy();
    await act(() => setLocalePreference("ja"));
    expect(screen.getByRole("heading", { name: "何に取り組みましょうか？" })).toBeTruthy();
  });
});
