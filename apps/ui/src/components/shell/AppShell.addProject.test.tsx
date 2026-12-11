// @vitest-environment jsdom

/**
 * One Add project dialog for the whole app (ADR-134 rule 4): crossing the
 * phone breakpoint while its work runs keeps the same dialog, so the work's
 * view, its reply and its result stay where the person left them.
 */
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { installPopupStubs } from "@/test/popups";

type Pending = {
  type: string;
  resolve: (value: unknown) => void;
  reject: (error: unknown) => void;
};

const daemon = vi.hoisted(() => ({
  /** Requests waiting for the test to answer them, oldest first. */
  held: [] as Pending[],
  /** Request types the test answers itself. */
  hold: new Set<string>(),
}));

const toasts = vi.hoisted(() => ({ pushToast: vi.fn() }));

vi.mock("@/lib/toast", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/toast")>();
  return { ...actual, pushToast: toasts.pushToast };
});

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const answer = (request: { type: string }): unknown => {
    switch (request.type) {
      case "browse_directories":
        return {
          type: "directories",
          listing: { path: "/code", parent: null, home: "/home/me", entries: [], git: false },
        };
      case "scan_session_imports":
        return {
          type: "session_imports",
          scan: {
            projects: [
              {
                key: "path:/home/me/api",
                path: "/home/me/api",
                name: "api",
                git: true,
                last_active: "2026-11-20T10:00:00Z",
                conversations: 4,
                importable: 4,
                recommended: true,
              },
            ],
            warnings: [],
            scanned_at: "2026-11-20T10:00:00Z",
          },
        };
      case "get_project_settings":
        return {
          type: "project_settings",
          settings: { managed_root: "/home/me/rein", default_managed_root: "/home/me/rein" },
        };
      default:
        return undefined;
    }
  };
  // Event subscriptions are no-ops; the test answers what it holds.
  const client = new Proxy(
    {
      request: (request: { type: string }) => {
        if (daemon.hold.has(request.type)) {
          return new Promise((resolve, reject) => {
            daemon.held.push({ type: request.type, resolve, reject });
          });
        }
        const reply = answer(request);
        return reply === undefined ? new Promise(() => {}) : Promise.resolve(reply);
      },
    },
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

import {
  applyImportEvent,
  getImportState,
  resetImportStoreForTests,
} from "@/features/projects/importStore";
import { ReinRequestError } from "@/lib/client/errors";
import "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { AppShell } from "./AppShell";

const initial = getState();

/** A window whose width can cross the phone breakpoint, telling who listens. */
function resizableWindow() {
  let phone = false;
  const listeners = new Set<(event: { matches: boolean }) => void>();
  window.matchMedia = ((query: string) => {
    const breakpoint = query.includes("max-width: 639px");
    return {
      get matches() {
        return breakpoint ? phone : false;
      },
      media: query,
      onchange: null,
      // Only the breakpoint's own query changes.
      addEventListener: (_: string, listener: (event: { matches: boolean }) => void) => {
        if (breakpoint) listeners.add(listener);
      },
      removeEventListener: (_: string, listener: (event: { matches: boolean }) => void) => {
        listeners.delete(listener);
      },
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
    };
  }) as unknown as typeof window.matchMedia;
  return (next: boolean) => {
    phone = next;
    for (const listener of [...listeners]) listener({ matches: next });
  };
}

function held(type: string): Pending {
  const index = daemon.held.findIndex((entry) => entry.type === type);
  // i18n-ignore-next-line: a test failure, not copy
  if (index < 0) throw new Error(`nothing held for ${type}`);
  const [entry] = daemon.held.splice(index, 1);
  return entry as Pending;
}

const picker = () => document.querySelector('[data-picker="computer"]');

let setPhone: (phone: boolean) => void;

beforeAll(installPopupStubs);
beforeEach(() => {
  vi.clearAllMocks();
  daemon.held.length = 0;
  daemon.hold.clear();
  resetImportStoreForTests();
  setPhone = resizableWindow();
  const base = getState();
  // Two connected computers, the Mac in front, Add project open on it.
  store.setState({
    ...base,
    focus: "mac",
    localHostId: "host_mac",
    machines: { mac: { name: "Mac" }, studio: { name: "Studio" } } as never,
    connection: { ...base.connection, status: "online" },
    elsewhere: {
      studio: {
        ...base,
        localHostId: "host_studio",
        connection: { ...base.connection, status: "online" },
      },
    } as never,
    ui: { ...base.ui, route: { kind: "inbox" }, addProjectOpen: true },
  });
});
afterEach(() => {
  cleanup();
  store.setState(initial);
  installPopupStubs();
});

describe("Add project across the phone breakpoint (ADR-134)", () => {
  it("keeps an unanswered add's view and takes its reply in the same opening", async () => {
    daemon.hold.add("add_project");
    render(<AppShell />);
    expect(picker()).not.toBeNull();
    const add = await screen.findByRole("button", { name: /^Add/ });
    await waitFor(() => expect((add as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(add);
    await screen.findByRole("button", { name: "Adding…" });
    expect(screen.queryByRole("radio", { name: /Open folder/ })).toBeNull();
    expect(picker()).toBeNull();

    // The window narrows to the phone layout before the daemon answers.
    act(() => setPhone(true));
    expect(screen.getByRole("button", { name: "Adding…" })).toBeDefined();
    expect(screen.queryByRole("radio", { name: /Open folder/ })).toBeNull();
    expect(picker()).toBeNull();

    await act(async () => {
      held("add_project").resolve({
        type: "project",
        project: {
          id: "project_1",
          host: "host_mac",
          path: "/code",
          name: "code",
          created_at: "2026-01-01T00:00:00Z",
          git: false,
        },
      });
    });
    // The reply closed the opening it was sent from.
    await waitFor(() => expect(getState().ui.addProjectOpen).toBe(false));
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Added code.", variant: "success" }),
    );
  });

  it("keeps an unanswered clone's view across the breakpoint, and shows its refusal there", async () => {
    daemon.hold.add("start_project_clone");
    render(<AppShell />);
    fireEvent.click(await screen.findByRole("radio", { name: /Clone/ }));
    const field = await screen.findByPlaceholderText(/github/);
    fireEvent.change(field, { target: { value: "https://github.com/acme/api" } });
    fireEvent.click(screen.getByRole("button", { name: "Clone" }));
    await screen.findByRole("button", { name: "Cloning…" });

    act(() => setPhone(true));
    expect(screen.queryByRole("radio", { name: /Open folder/ })).toBeNull();
    expect(screen.queryByRole("radio", { name: /Import/ })).toBeNull();
    expect(picker()).toBeNull();

    await act(async () => {
      // A daemon refusal, as a response frame carries it.
      held("start_project_clone").reject(
        new ReinRequestError({
          code: "invalid_request",
          message: "No such repository",
          hint: null,
        }),
      );
    });
    // The refusal lands in the dialog it was sent from, not a notice.
    expect((await screen.findByRole("alert")).textContent).toContain("No such repository");
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("shows a running import's result in the dialog after the window crosses the breakpoint", async () => {
    render(<AppShell />);
    fireEvent.click(await screen.findByRole("radio", { name: /Import/ }));
    const start = await screen.findByRole("button", { name: "Import 1 project" });
    await waitFor(() => expect((start as HTMLButtonElement).disabled).toBe(false));
    daemon.hold.add("import_sessions");
    fireEvent.click(start);
    await act(async () => {
      held("import_sessions").resolve({
        type: "session_import_status",
        progress: {
          import_id: "imp_mac",
          running: true,
          projects_done: 0,
          projects_total: 1,
          conversations_done: 0,
          conversations_total: 4,
          imported: 0,
          skipped: 0,
          failed: 0,
          current_project: "api",
          warnings: [],
          finished_at: null,
        },
      });
    });
    await waitFor(() => expect(getImportState().progress?.running).toBe(true));

    act(() => setPhone(true));
    act(() => setPhone(false));
    act(() =>
      applyImportEvent(
        {
          import_id: "imp_mac",
          running: false,
          projects_done: 1,
          projects_total: 1,
          conversations_done: 4,
          conversations_total: 4,
          imported: 4,
          skipped: 0,
          failed: 0,
          current_project: null,
          warnings: [],
          finished_at: "2026-11-20T10:01:00Z",
        },
        "mac",
      ),
    );
    // Said once: in the dialog that shows the run, not lost between layouts.
    expect(await screen.findByText(/Imported 4 conversations/)).toBeDefined();
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });
});
