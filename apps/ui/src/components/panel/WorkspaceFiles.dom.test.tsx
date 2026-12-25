// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { clearWorkspaceFilesCache } from "@/features/composer/workspaceFiles";
import type { FileEntry } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, takePendingIdePath } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";

const daemon = vi.hoisted(() => ({
  finds: true,
  found: { paths: [] as string[], truncated: false },
  queries: [] as string[],
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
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
        name: path,
        path,
        kind,
        size_bytes: 1,
        modified_at: null,
        git_status: path === "main.ts" ? "modified" : null,
      });
      return {
        type: "fs_listing",
        listing: {
          workspace: "/work",
          path: body.path,
          entries: [entry("services", "directory"), entry("main.ts", "file")],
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
  clearWorkspaceFilesCache();
  takePendingIdePath();
});
afterEach(cleanup);

async function filter(query: string): Promise<void> {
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
