// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { clearWorkspaceFilesCache } from "@/features/composer/workspaceFiles";
import type { Event, FileEntry } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, takePendingIdePath } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";

const daemon = vi.hoisted(() => ({
  finds: true,
  found: { paths: [] as string[], truncated: false },
  queries: [] as string[],
  /** What a folder holds, by its path; `null` once it is gone. */
  folders: {} as Record<string, string[] | null>,
  listed: [] as string[],
  /** Holds the answer to the next listing until it is called. */
  hold: null as Promise<void> | null,
  ready: new Set<() => void>(),
  events: new Set<(envelope: { event: unknown }) => void>(),
  /** Workspaces watched now, and what tells their views that changes were missed. */
  watched: [] as Array<{ workspace: string; missed: (() => void) | undefined }>,
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  onConnectionReady: (listener: () => void) => {
    daemon.ready.add(listener);
    return () => daemon.ready.delete(listener);
  },
  onAppEvent: (listener: (envelope: { event: unknown }) => void) => {
    daemon.events.add(listener);
    return () => daemon.events.delete(listener);
  },
  getClient: () => ({
    get fsFindFiles() {
      return daemon.finds;
    },
    request: async (body: { type: string; path?: string; query?: string }) => {
      if (body.type === "fs_find_files") {
        daemon.queries.push(body.query ?? "");
        return { type: "fs_files", ...daemon.found };
      }
      const entry = (path: string, kind: FileEntry["kind"]): FileEntry => ({
        name: path.split("/").at(-1) ?? path,
        path,
        kind,
        size_bytes: 1,
        modified_at: null,
        git_status: path === "main.ts" ? "modified" : null,
      });
      const folder = body.path ?? "";
      const held = daemon.hold;
      daemon.hold = null;
      daemon.listed.push(folder);
      // As it was when asked for: a slow answer is an old one.
      const inside = daemon.folders[folder];
      await held;
      if (inside === null) throw new ReinRequestError(protoError("not_found", "no such folder"));
      return {
        type: "fs_listing",
        listing: {
          workspace: "/work",
          path: body.path,
          entries: inside
            ? inside.map((name) => entry(folder ? `${folder}/${name}` : name, "file"))
            : [entry("services", "directory"), entry("main.ts", "file")],
          truncated: false,
        },
      };
    },
  }),
}));

vi.mock("@/lib/client/fsWatch", () => ({
  retainWorkspaceWatch: (_host: string, workspace: string, missed?: () => void) => {
    const watch = { workspace, missed };
    daemon.watched.push(watch);
    return () => {
      daemon.watched = daemon.watched.filter((held) => held !== watch);
    };
  },
}));

import {
  FIND_REFRESH_MS,
  forgetKeptTrees,
  TREE_REFRESH_MS,
  WorkspaceFiles,
} from "./WorkspaceFiles";

await ensureNamespaces(["ide", "composer"]);
beforeAll(installPopupStubs);

beforeEach(() => {
  daemon.finds = true;
  daemon.found = { paths: [], truncated: false };
  daemon.queries.length = 0;
  daemon.folders = {};
  daemon.listed.length = 0;
  daemon.hold = null;
  clearWorkspaceFilesCache();
  forgetKeptTrees();
  takePendingIdePath();
});
afterEach(cleanup);

function files(workspace = "/work") {
  return (
    <WorkspaceFiles
      host="host_1"
      workspace={workspace}
      workspaceName="work"
      agentChanges={null}
      onOpenAgentChanges={() => undefined}
      onOpenPreview={() => undefined}
    />
  );
}

async function show(): Promise<void> {
  render(files());
  await screen.findByTitle("main.ts");
}

async function filter(query: string): Promise<void> {
  await show();
  fireEvent.change(screen.getByRole("textbox", { name: "Filter files" }), {
    target: { value: query },
  });
}

describe("the Files filter (ADR-256)", () => {
  it("finds a file in a folder nobody opened, names the folder and opens it", async () => {
    const path = "services/api/src/billing/Invoice.java";
    daemon.found = { paths: [path], truncated: false };
    await filter("invoice");
    const row = await screen.findByTitle(path);
    expect(row.textContent).toContain("Invoice.java");
    expect(row.textContent).toContain("services/api/src/billing");
    expect(daemon.queries).toEqual(["invoice"]);
    fireEvent.click(screen.getByText("Invoice.java"));
    expect(getState().ui.pendingIdePath).toBe(path);
  });

  it("does not claim that nothing matches before the daemon has answered", async () => {
    await filter("zzz");
    expect(screen.queryByText(/No files match/)).toBeNull();
    await screen.findByText("No files match “zzz”.");
  });

  it("says when only the first matches are listed", async () => {
    daemon.found = { paths: ["main.ts", "domain.ts"], truncated: true };
    await filter("main");
    await screen.findByText("Showing the first 2 matches. Keep typing to narrow the list.");
    // A listed file keeps its git badge.
    expect(screen.getByTitle("main.ts").textContent).toContain("M");
  });

  it("filters the open folders with a daemon that cannot find files", async () => {
    daemon.finds = false;
    await filter("main");
    await waitFor(() => expect(screen.queryByTitle("services")).toBeNull());
    expect(screen.getByTitle("main.ts")).toBeTruthy();
    expect(daemon.queries).toEqual([]);
  });
});

describe("the Files tree after a reconnect", () => {
  const reconnect = () =>
    act(async () => {
      for (const listener of [...daemon.ready]) listener();
    });
  const press = () => fireEvent.click(screen.getByText("services"));

  it("shows what changed in an open folder", async () => {
    daemon.folders = { services: ["old.ts"] };
    await show();
    press();
    await screen.findByTitle("services/old.ts");
    daemon.folders = { services: ["new.ts"] };
    await reconnect();
    await screen.findByTitle("services/new.ts");
    expect(screen.queryByTitle("services/old.ts")).toBeNull();
  });

  it("lists a folder closed before the gap when it opens again", async () => {
    daemon.folders = { services: ["old.ts"] };
    await show();
    press();
    await screen.findByTitle("services/old.ts");
    press();
    await waitFor(() => expect(screen.queryByTitle("services/old.ts")).toBeNull());
    daemon.folders = { services: ["new.ts"] };
    daemon.listed.length = 0;
    await reconnect();
    expect(daemon.listed).toEqual([""]);
    press();
    await screen.findByTitle("services/new.ts");
  });

  it("still fills a folder that was opening when the connection came back", async () => {
    daemon.folders = { services: ["a.ts"] };
    await show();
    let answer: () => void = () => undefined;
    daemon.hold = new Promise<void>((resolve) => {
      answer = resolve;
    });
    press();
    await reconnect();
    await act(async () => answer());
    await screen.findByTitle("services/a.ts");
  });

  it("closes a folder that is gone and keeps the tree", async () => {
    daemon.folders = { services: ["old.ts"] };
    await show();
    press();
    await screen.findByTitle("services/old.ts");
    daemon.folders = { services: null };
    await reconnect();
    await waitFor(() => expect(screen.queryByTitle("services/old.ts")).toBeNull());
    expect(screen.getByTitle("main.ts")).toBeTruthy();
  });
});

describe("the Files tree beside a working agent (ADR-294)", () => {
  const emit = (event: Event) =>
    act(async () => {
      for (const listener of [...daemon.events]) listener({ event });
    });
  const changed = (...paths: string[]) =>
    emit({
      type: "fs_changed_batch",
      workspace: "/work",
      changes: paths.map((path) => ({ path, change: "created" as const })),
      rescan: false,
    } as unknown as Event);
  const wait = () => act(() => new Promise<void>((done) => setTimeout(done, TREE_REFRESH_MS * 2)));
  const open = async () => {
    fireEvent.click(screen.getByText("services"));
    await screen.findByTitle("services/old.ts");
    daemon.listed.length = 0;
  };

  it("shows a file made in an open folder, reading that folder only, once", async () => {
    daemon.folders = { services: ["old.ts"] };
    await show();
    await open();
    daemon.folders = { services: ["old.ts", "new.ts"] };
    await changed("services/new.ts", "services/new.ts.tmp");
    await changed("services/new.ts");
    await screen.findByTitle("services/new.ts");
    await wait();
    expect(daemon.listed).toEqual(["services"]);
  });

  it("drops a file deleted from the workspace's own folder", async () => {
    daemon.folders = { "": ["main.ts", "gone.ts"] };
    await show();
    screen.getByTitle("gone.ts");
    daemon.folders = { "": ["main.ts"] };
    await changed("gone.ts");
    await waitFor(() => expect(screen.queryByTitle("gone.ts")).toBeNull());
  });

  it("reads nothing for a change in a folder nobody opened or another workspace", async () => {
    await show();
    daemon.listed.length = 0;
    await changed("services/deep/inside.ts");
    await emit({
      type: "fs_changed",
      workspace: "/other",
      path: "main.ts",
      change: "modified",
    } as unknown as Event);
    await wait();
    expect(daemon.listed).toEqual([]);
  });

  it("reads a folder again that changed while its first answer was on its way", async () => {
    daemon.folders = { services: ["old.ts"] };
    await show();
    let answer: () => void = () => undefined;
    daemon.hold = new Promise<void>((resolve) => {
      answer = resolve;
    });
    daemon.listed.length = 0;
    fireEvent.click(screen.getByText("services"));
    await waitFor(() => expect(daemon.listed).toEqual(["services"]));
    daemon.folders = { services: ["old.ts", "new.ts"] };
    await changed("services/new.ts");
    await wait();
    // Not beside the first: the older answer could land last.
    expect(daemon.listed).toEqual(["services"]);
    await act(async () => answer());
    await screen.findByTitle("services/old.ts");
    await screen.findByTitle("services/new.ts");
    await wait();
    expect(daemon.listed).toEqual(["services", "services"]);
  });

  it("reads everything open again when changes were lost or missed", async () => {
    daemon.folders = { services: ["old.ts"] };
    await show();
    await open();
    await emit({
      type: "fs_changed_batch",
      workspace: "/work",
      changes: [],
      rescan: true,
    } as unknown as Event);
    await wait();
    expect(daemon.listed.sort()).toEqual(["", "services"]);
    daemon.listed.length = 0;
    await act(async () => daemon.watched[0]?.missed?.());
    expect(daemon.listed.sort()).toEqual(["", "services"]);
  });

  it("looks for a typed filter's matches again when files are made, and on reconnect", async () => {
    daemon.found = { paths: ["services/one.ts"], truncated: false };
    await filter("one");
    await screen.findByTitle("services/one.ts");
    // An edit changes no name.
    await emit({
      type: "fs_changed",
      workspace: "/work",
      path: "services/one.ts",
      change: "modified",
    } as unknown as Event);
    daemon.found = { paths: ["services/one.ts", "services/done.ts"], truncated: false };
    await changed("services/done.ts");
    // What was found stays on screen meanwhile.
    expect(screen.getByTitle("services/one.ts")).toBeTruthy();
    expect(daemon.queries).toEqual(["one"]);
    await waitFor(() => expect(screen.getByTitle("services/done.ts")).toBeTruthy(), {
      timeout: FIND_REFRESH_MS * 3,
    });
    expect(daemon.queries).toEqual(["one", "one"]);
    daemon.found = { paths: ["services/done.ts"], truncated: false };
    await act(async () => {
      for (const listener of [...daemon.ready]) listener();
    });
    await waitFor(() => expect(screen.queryByTitle("services/one.ts")).toBeNull());
  });

  it("starts from the tree shown last time, reads it again, and watches only while shown", async () => {
    daemon.folders = { services: ["old.ts"] };
    await show();
    await open();
    expect(daemon.watched.map((watch) => watch.workspace)).toEqual(["/work"]);
    cleanup();
    expect(daemon.watched).toEqual([]);
    daemon.folders = { services: ["new.ts"] };
    render(files());
    // No skeleton, and the folder is still open.
    expect(screen.getByTitle("services/old.ts")).toBeTruthy();
    await screen.findByTitle("services/new.ts");
  });

  it("never shows one workspace's files in another", async () => {
    const { rerender } = render(files());
    await screen.findByTitle("main.ts");
    let answer: () => void = () => undefined;
    daemon.hold = new Promise<void>((resolve) => {
      answer = resolve;
    });
    rerender(files("/other"));
    expect(screen.queryByTitle("main.ts")).toBeNull();
    await act(async () => answer());
    await screen.findByTitle("main.ts");
  });
});
