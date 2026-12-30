// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { installPopupStubs } from "@/test/popups";

// Nothing answers: a phone with no computer has no daemon to ask.
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    getClient: () =>
      new Proxy(
        { request: () => new Promise(() => {}) },
        {
          get: (target, key) =>
            key in target ? target[key as keyof typeof target] : () => () => {},
        },
      ),
  };
});

import { LiveHostsForm } from "@/features/remote/SettingsRemote";
import { drafts } from "@/lib/drafts";
import "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { endRefusals, noteLeft } from "@/lib/store/refusals";
import { AppShell } from "./AppShell";
import { OfflineBanner } from "./OfflineBanner";

const initial = getState();

/** A phone app with nothing to connect to; the client never dialed. */
function noComputer(): void {
  store.setState({
    ...getState(),
    noComputer: true,
    loadingThreads: false,
    connection: { ...getState().connection, status: "offline", attempt: 0, error: null },
    ui: { ...getState().ui, route: { kind: "inbox" } },
  });
}

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
});

describe("a phone with no computer (ADR-083)", () => {
  it("shows the empty state in the wide layout too (rotated phone, tablet)", () => {
    // The popup stubs answer every media query with false: wider than 639px.
    expect(window.matchMedia("(max-width: 639px)").matches).toBe(false);
    noComputer();
    render(<AppShell />);
    expect(screen.getByRole("heading", { name: "No computer connected" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add a computer" })).toBeTruthy();
    // The sidebar does not call it offline either.
    expect(screen.queryByText("Offline")).toBeNull();
    expect(screen.queryByRole("button", { name: "Reconnect" })).toBeNull();
  });

  it("offers nothing in the wide sidebar that needs a computer", () => {
    noComputer();
    store.setState({
      ...getState(),
      ui: { ...getState().ui, layout: { ...getState().ui.layout, sidebarOpen: true } },
    });
    render(<AppShell />);
    // No new thread, no project to add: they would go to a stopped client.
    expect(screen.queryByRole("button", { name: "New thread" })).toBeNull();
    expect(screen.queryByText("No projects yet")).toBeNull();
    expect(screen.queryByRole("button", { name: /Add a project/ })).toBeNull();
    // The one way forward is in the main pane.
    expect(screen.getByRole("button", { name: "Add a computer" })).toBeTruthy();
  });

  it("still offers in the sidebar what was written for the computer that left", () => {
    noComputer();
    store.setState({
      ...getState(),
      focus: null,
      ui: { ...getState().ui, layout: { ...getState().ui.layout, sidebarOpen: true } },
    });
    drafts.writeThreadDraft("host_atlas", "t_1", "Use the other API");
    drafts.flush();
    noteLeft(() => true, [{ target: "machine:m_atlas", name: "atlas", host: "host_atlas" }]);
    render(<AppShell />);
    expect(screen.getByRole("button", { name: "1 unsent" })).toBeTruthy();
    drafts.clearThreadDraft("host_atlas", "t_1");
    endRefusals(() => true);
  });

  it("is not reported as offline", () => {
    noComputer();
    const { container } = render(<OfflineBanner />);
    expect(container.textContent).toBe("");
    expect(screen.queryByRole("button", { name: "Reconnect" })).toBeNull();
  });

  it("reads as a quiet line in Settings → Hosts, not a red Offline", () => {
    noComputer();
    render(<LiveHostsForm />);
    const line = screen.getByText("No computer connected");
    expect(line.className).toContain("q-muted");
    expect(screen.queryByText("Offline")).toBeNull();
  });
});
