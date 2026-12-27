// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { clearWorkspaceFilesCache } from "@/features/composer/workspaceFiles";
import type { FileEntry } from "@/gen";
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
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  onConnectionReady: (listener: () => void) => {
    daemon.ready.add(listener);
    return () => daemon.ready.delete(listener);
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
      await held;
      const inside = daemon.folders[folder];
      if (inside === null) throw new ReinRequestError(protoError("not_found", "no such folder"));
      return {
        type: "fs_listing",
        listing: {
          workspace: "/work",
          path: body.path,
          entries: inside
            ? inside.map((name) => entry(`${folder}/${name}`, "file"))
            : [entry("services", "directory"), entry("main.ts", "file")],
          truncated: false,
        },
      };
    },
  }),
}));

import { WorkspaceFiles } from "./WorkspaceFiles";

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
  takePendingIdePath();
});
afterEach(cleanup);

async function show(): Promise<void> {
  render(
    <WorkspaceFiles
      host="host_1"
      workspace="/work"
      workspaceName="work"
      agentChanges={null}
      onOpenAgentChanges={() => undefined}
      onOpenPreview={() => undefined}
    />,
  );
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
