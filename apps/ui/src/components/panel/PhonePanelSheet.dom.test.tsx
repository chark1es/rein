// @vitest-environment jsdom

import { waitFor } from "@testing-library/react";
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { DIALOG_NAMESPACES } from "@/components/shell/lazyDialogs";
import type { ServersState } from "@/features/servers/serversStore";
import type { LocalServersView, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { closePreview, getState, openPreview } from "@/lib/store/appStore";
import { PhonePanelSheet } from "./PhonePanelSheet";

// The sheet's dialog opens into a portal jsdom never shows; its contents are
// what this tests.
vi.mock("@/components/ui/sheet", () => {
  const Pass = ({ children }: { children?: ReactNode }) => <div>{children}</div>;
  return { Sheet: Pass, SheetContent: Pass, SheetTitle: Pass, SheetClose: Pass };
});

const servers = vi.hoisted(() => ({ state: null as ServersState | null }));
/** The computer's Labs → Devices switch (ADR-153); `null` without the device hub. */
const devices = vi.hoisted(() => ({ enabled: null as boolean | null }));

vi.mock("@/features/servers/serversStore", () => ({
  useThreadServers: (threadId: string | null) => (threadId ? servers.state : null),
}));

vi.mock("./usePanelChanges", () => ({
  usePanelChanges: () => ({
    changes: { files: [] },
    turns: [],
    turnId: null,
    selectTurn: () => undefined,
    added: 0,
    removed: 0,
    error: null,
    loading: false,
    diffs: {},
    diffsLoading: false,
  }),
}));

vi.mock("@/features/subagents/subagentStore", async (original) => ({
  ...(await original<typeof import("@/features/subagents/subagentStore")>()),
  loadSubagents: async () => undefined,
  useSubagentCount: () => ({ total: 0, waiting: 0 }),
  useSubagentViews: () => [],
}));

const client = vi.hoisted(() => ({
  sameComputer: false,
  isMock: false,
  localServers: true,
  onReady: () => () => undefined,
  onStatus: () => () => undefined,
  get devices() {
    return devices.enabled;
  },
  onDevicesChanged: () => () => undefined,
  request: () => new Promise(() => undefined),
}));

vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    // One client, as the app keeps.
    getClient: () => client,
  };
});

const thread = {
  thread_id: "t1",
  title: "Fix the build",
  host: "h1",
  workspace_path: "/w",
} as ThreadSummary;

function view(patch: Partial<LocalServersView> = {}): ServersState {
  return {
    status: "ready",
    error: null,
    view: {
      thread_id: "t1",
      servers: [],
      discovery: "on",
      tunnel: "available",
      ...patch,
    },
  };
}

let root: Root | null = null;

let container = document.createElement("div");

async function sheet(initialTab: "changes" | "preview") {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () =>
    root?.render(
      <PhonePanelSheet thread={thread} initialTab={initialTab} onClose={() => undefined} />,
    ),
  );
  await settle();
  return container;
}

// The Preview tab and its Servers list load on first use; loaded here,
// React's lazy parts resolve within a tick. The sheet's loader awaits these
// namespaces before its first frame, so the Preview strings are in from the
// start, as in the app, rather than whenever their import lands.
beforeAll(async () => {
  await ensureNamespaces(DIALOG_NAMESPACES.phonePanelSheet);
  await import("@/features/preview/PreviewPanel");
  await import("@/features/servers/ServersList");
});

/** Lets the Servers list, which loads on first use, land. */
const settle = () =>
  act(async () => {
    for (let step = 0; step < 5; step += 1) await new Promise((resolve) => setTimeout(resolve, 0));
  });

const tab = (label: string) =>
  [...document.querySelectorAll("[role=tab]")].find((element) => element.textContent === label);

/** Waits until the sheet shows `text`, once its lazy parts have landed. */
const shows = (text: string) =>
  waitFor(() => expect(container.textContent).toContain(text), { timeout: 5000 });

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  closePreview();
  servers.state = view();
  devices.enabled = null;
});

afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
});

describe("the phone sheet's Preview segment", () => {
  it("is there with no file open and no servers", async () => {
    await sheet("changes");
    await waitFor(() => expect(tab("Preview")).toBeDefined(), { timeout: 5000 });
  });

  it("says when nothing runs, when the computer needs an update, and when the tunnel is off", async () => {
    await sheet("preview");
    await shows("No servers running");
    act(() => root?.unmount());

    servers.state = { status: "unsupported", view: null, error: null };
    await sheet("preview");
    await shows("Update rein on this computer");
    act(() => root?.unmount());

    servers.state = view({
      tunnel: "turned_off",
      servers: [
        {
          port: 5173,
          all_interfaces: false,
          process_name: "node",
          pid: 1,
          source: { kind: "agent" },
        },
      ],
    });
    await sheet("preview");
    await shows("preview tunnel is off");
  });

  it("goes back from an open file to the thread's servers", async () => {
    act(() => openPreview("site/index.html", "t1"));
    const body = await sheet("preview");
    const back = await waitFor(
      () => {
        const found = body.querySelector<HTMLButtonElement>('button[aria-label="Back to servers"]');
        expect(found).not.toBeNull();
        return found;
      },
      { timeout: 5000 },
    );
    expect(body.textContent).not.toContain("No servers running");
    act(() => back?.click());
    expect(getState().ui.preview).toBeNull();
    await shows("No servers running");
  });
});

describe("the phone sheet's Device segment (ADR-153)", () => {
  it("is there only while the computer's Devices switch is on", async () => {
    await sheet("changes");
    expect(tab("Device")).toBeUndefined();
    act(() => root?.unmount());

    devices.enabled = false;
    await sheet("changes");
    expect(tab("Device")).toBeUndefined();
    act(() => root?.unmount());

    devices.enabled = true;
    await sheet("changes");
    expect(tab("Device")).toBeDefined();
  });
});
