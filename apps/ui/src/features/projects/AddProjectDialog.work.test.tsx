// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ImportProgress, ImportScan } from "@/gen";
/**
 * The Add project dialog with the real import and clone stores (ADR-134
 * rule 4): while its own work runs it shows only that work, a computer
 * change detaches it, and its end is said once, in the dialog or in a toast.
 */
import { ensureNamespaces } from "@/lib/i18n";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import "@/lib/i18n";

type Machine = "mac" | "studio";

const app = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  const up: Record<string, boolean> = { mac: true, studio: true };
  const state = {
    ui: { addProjectOpen: true },
    focus: "mac" as string | null,
    elsewhere: { studio: {} } as Record<string, unknown>,
    machines: { mac: { name: "Mac" }, studio: { name: "Studio" } } as Record<
      string,
      { name: string }
    >,
    localHostId: "host_mac" as string | null,
    hosts: {} as Record<string, { name: string }>,
    connection: { status: "online" },
  };
  const notify = () => {
    for (const listener of listeners) listener();
  };
  /** Brings computer `key` to the front, as moveFrontNow does. */
  const front = (key: string) => {
    const others = [state.focus, ...Object.keys(state.elsewhere)].filter(
      (other): other is string => other !== null && other !== key,
    );
    Object.assign(state, {
      focus: key,
      elsewhere: Object.fromEntries(others.map((other) => [other, {}])),
      localHostId: `host_${key}`,
      connection: { status: up[key] ? "online" : "reconnecting" },
    });
    notify();
  };
  /** Computer `key`'s connection drops or comes back. */
  const connected = (key: string, value: boolean) => {
    up[key] = value;
    if (state.focus === key) state.connection = { status: value ? "online" : "reconnecting" };
    notify();
  };
  return { state, listeners, notify, front, connected, up };
});

const clients = vi.hoisted(
  () => ({}) as Record<string, { request: (request: { type: string }) => Promise<unknown> }>,
);
const toasts = vi.hoisted(() => ({
  pushToast: vi.fn(),
  progressToast: vi.fn(),
  dismissToast: vi.fn(),
}));
const loadProjects = vi.hoisted(() => vi.fn(async () => undefined));

vi.mock("@/lib/store/appStore", async () => {
  const { useSyncExternalStore: useStore } = await import("react");
  const subscribe = (listener: () => void) => {
    app.listeners.add(listener);
    return () => app.listeners.delete(listener);
  };
  return {
    useApp: <T,>(selector: (state: typeof app.state) => T): T =>
      useStore(subscribe, () => selector(app.state)),
    store: { subscribe },
    getState: () => app.state,
    frontMachine: (state = app.state) => state.focus ?? "local",
    connectedMachines: (state = app.state) => [
      ...(state.focus ? [state.focus] : []),
      ...Object.keys(state.elsewhere),
    ],
    sliceFor: (key: string) => ({
      connection: { status: app.up[key] ? "online" : "reconnecting" },
      localHostId: `host_${key}`,
    }),
    machineRef: (key?: string | null) => {
      const machine = key ?? app.state.focus ?? "local";
      const client = clients[machine];
      return client ? { machine, client } : null;
    },
    onMachineReady: () => () => undefined,
    newStartId: () => crypto.randomUUID(),
    moveFrontNow: vi.fn((key: string) => app.front(key)),
    closeAddProject: vi.fn(() => {
      app.state.ui = { addProjectOpen: false };
      app.notify();
    }),
    pushToast: toasts.pushToast,
    openNewThread: vi.fn(),
  };
});

vi.mock("@/lib/toast", () => toasts);

vi.mock("./store", () => ({
  loadProjects,
  shortPath: (path: string) => path,
  useProjects: (selector: (state: { home: string | null }) => unknown) =>
    selector({ home: "/home/me" }),
  getProjectsState: () => ({ home: "/home/me", byMachine: {} }),
  rememberProject: vi.fn(),
  addProject: vi.fn(async () => ({ error: "nope" })),
  browseDirectories: vi.fn(async () => ({
    listing: { path: "/code", parent: null, home: "/home/me", entries: [], git: false },
  })),
}));

import { AddProjectDialog } from "./AddProjectDialog";
import { resetCloneStoreForTests } from "./cloneStore";
import { ImportPanel } from "./ImportPanel";
import { applyImportEvent, getImportState, resetImportStoreForTests } from "./importStore";

await ensureNamespaces(["dialogs"]);

function scan(): ImportScan {
  return {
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
  };
}

function run(patch: Partial<ImportProgress> = {}): ImportProgress {
  return {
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
    ...patch,
  };
}

const ended = () =>
  run({ running: false, projects_done: 1, conversations_done: 4, imported: 4, finished_at: "x" });

/** A daemon that scans, imports and reads its project settings. */
function daemon(machine: Machine) {
  return {
    request: vi.fn(async (request: { type: string }) => {
      switch (request.type) {
        case "scan_session_imports":
          return { type: "session_imports", scan: scan() };
        case "import_sessions":
          return {
            type: "session_import_status",
            progress: run({ import_id: `imp_${machine}` }),
          };
        case "get_project_settings":
          return {
            type: "project_settings",
            settings: { managed_root: "/home/me/rein", default_managed_root: "/home/me/rein" },
          };
        default:
          throw new Error(`unexpected ${request.type}`);
      }
    }),
  };
}

const picker = () => document.querySelector<HTMLButtonElement>('[data-picker="computer"]');

/** Opens Import on the dialog's computer and starts importing what it recommends. */
async function startImportHere() {
  fireEvent.click(screen.getByRole("radio", { name: /Import/ }));
  const start = await screen.findByRole("button", { name: "Import 1 project" });
  await waitFor(() => expect((start as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(start);
  await waitFor(() => expect(getImportState().progress?.running).toBe(true));
}

beforeEach(() => {
  vi.clearAllMocks();
  clients.mac = daemon("mac");
  clients.studio = daemon("studio");
  app.up.mac = true;
  app.up.studio = true;
  app.state.ui = { addProjectOpen: true };
  app.front("mac");
  resetImportStoreForTests();
  resetCloneStoreForTests();
});

afterEach(cleanup);

describe("the dialog shows only its own work while it runs (ADR-134 rule 4)", () => {
  it("detaches an import on a computer change, is the Mac's own form back on the Mac, and ends the import in one toast", async () => {
    render(<AddProjectDialog />);
    await startImportHere();
    // Only the run: no other way to add, no computer to move to.
    expect(screen.queryByRole("radio", { name: /Open folder/ })).toBeNull();
    expect(picker()).toBeNull();

    // The Mac drops: the run shows as interrupted, with the computer choice.
    act(() => app.connected("mac", false));
    expect(picker()?.disabled).toBe(false);
    fireEvent.pointerDown(picker() as HTMLButtonElement, { button: 0, pointerType: "mouse" });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /Studio/ }));
    expect(app.state.focus).toBe("studio");
    expect(getImportState().progress).toBeNull();
    expect(screen.getByRole("radio", { name: /Open folder/ })).toBeDefined();

    // The Mac is back and chosen again while its run still goes on there.
    act(() => app.connected("mac", true));
    fireEvent.pointerDown(picker() as HTMLButtonElement, { button: 0, pointerType: "mouse" });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /Mac/ }));
    expect(app.state.focus).toBe("mac");
    await screen.findByRole("button", { name: "Import 1 project" });
    expect(picker()?.disabled).toBe(false);
    expect(screen.getByRole("radio", { name: /Open folder/ })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Importing…" })).toBeNull();

    act(() => {
      applyImportEvent(ended(), "mac");
      applyImportEvent(ended(), "mac");
    });
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations.", variant: "success" }),
    );
    expect(loadProjects).toHaveBeenCalledTimes(1);
    expect(loadProjects).toHaveBeenCalledWith("mac", { force: true });
  });

  it("ends an import sent to the background in one toast, though the Welcome page's pane is on screen", async () => {
    // The Welcome page's own import pane stays mounted under the dialog.
    render(
      <>
        <ImportPanel machine="mac" />
        <AddProjectDialog />
      </>,
    );
    await startImportHere();
    fireEvent.click(screen.getByRole("button", { name: "Continue in background" }));
    expect(app.state.ui.addProjectOpen).toBe(false);
    expect(getImportState().progress).toBeNull();

    act(() => {
      applyImportEvent(run({ import_id: "imp_mac", conversations_done: 2 }), "mac");
      applyImportEvent(ended(), "mac");
      applyImportEvent(ended(), "mac");
    });
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations." }),
    );
    expect(loadProjects).toHaveBeenCalledTimes(1);
  });
});
