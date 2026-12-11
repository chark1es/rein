// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import "@/lib/i18n";

import type { ImportProgress, ImportScan } from "@/gen";

const mock = vi.hoisted(() => {
  const state: {
    machine: string | null;
    scan: ImportScan | null;
    loading: boolean;
    error: string | null;
    selected: string[];
    reviewAll: boolean;
    progress: ImportProgress | null;
    starting: boolean;
  } = {
    machine: "local",
    scan: null,
    loading: false,
    error: null,
    selected: [],
    reviewAll: false,
    progress: null,
    starting: false,
  };
  const leave = vi.fn();
  return { state, loadImportScan: vi.fn(), leave, showImportPane: vi.fn(() => leave) };
});

vi.mock("@/lib/client/frames", () => ({ onImportFrame: () => () => {} }));

vi.mock("./store", () => ({
  shortPath: (path: string) => path,
  loadProjects: vi.fn(),
}));

vi.mock("./importStore", () => ({
  useImportState: (selector: (value: typeof mock.state) => unknown) => selector(mock.state),
  loadImportScan: mock.loadImportScan,
  applyImportEvent: vi.fn(),
  selectAllImportProjects: vi.fn(),
  selectNoImportProjects: vi.fn(),
  setReviewAll: vi.fn(),
  showImportPane: mock.showImportPane,
  startImport: vi.fn(),
  toggleImportProject: vi.fn(),
  visibleProjects: (scan: ImportScan | null) => scan?.projects ?? [],
}));

import { ImportPanel } from "./ImportPanel";

afterEach(cleanup);

describe("ImportPanel", () => {
  it("counts as showing its computer's run only while it is on screen (ADR-134)", () => {
    // Switching the dialog to another mode unmounts the pane: a run that
    // ends then is a toast (importStore test).
    const view = render(<ImportPanel machine="mac" />);
    expect(mock.showImportPane).toHaveBeenCalledWith("mac");
    expect(mock.leave).not.toHaveBeenCalled();
    view.unmount();
    expect(mock.leave).toHaveBeenCalledTimes(1);
  });

  it("shows the limits a scan hit and the projects it found", () => {
    mock.state.scan = {
      projects: [
        {
          key: "path:/code/api",
          path: "/code/api",
          name: "api",
          git: true,
          last_active: "2026-11-20T10:00:00Z",
          conversations: 4,
          importable: 2,
          recommended: true,
        },
      ],
      warnings: ["api holds more than 4 GiB of transcripts; older conversations were not scanned."],
      scanned_at: "2026-11-20T10:00:00Z",
    };

    render(<ImportPanel machine="local" />);

    expect(screen.getByText("api")).toBeDefined();
    expect(screen.getByText(/api holds more than 4 GiB of transcripts/)).toBeDefined();
  });

  it("shows the current counts of a run reopened mid-import", () => {
    mock.state.scan = {
      projects: [
        {
          key: "path:/code/api",
          path: "/code/api",
          name: "api",
          git: true,
          last_active: "2026-11-20T10:00:00Z",
          conversations: 60,
          importable: 60,
          recommended: true,
        },
      ],
      warnings: [],
      scanned_at: "2026-11-20T10:00:00Z",
    };
    mock.state.progress = {
      import_id: "imp_1",
      running: true,
      projects_done: 0,
      projects_total: 1,
      conversations_done: 37,
      conversations_total: 60,
      imported: 30,
      skipped: 7,
      failed: 0,
      current_project: "api",
      warnings: [],
      finished_at: null,
    };

    render(<ImportPanel machine="local" />);

    expect(screen.getByText("Importing 37 of 60…")).toBeDefined();
  });

  it("reads the scan of the computer the dialog moves to, never showing the previous one's under it", () => {
    mock.loadImportScan.mockClear();
    mock.state.machine = "mac";
    mock.state.progress = null;
    mock.state.scan = {
      projects: [
        {
          key: "path:/Users/me/mac-only",
          path: "/Users/me/mac-only",
          name: "mac-only",
          git: true,
          last_active: "2026-11-20T10:00:00Z",
          conversations: 3,
          importable: 3,
          recommended: true,
        },
      ],
      warnings: [],
      scanned_at: "2026-11-20T10:00:00Z",
    };

    const view = render(<ImportPanel machine="mac" />);
    expect(mock.loadImportScan).toHaveBeenLastCalledWith("mac");
    expect(screen.getByText("mac-only")).toBeDefined();

    view.rerender(<ImportPanel machine="studio" />);
    expect(mock.loadImportScan).toHaveBeenLastCalledWith("studio");
    expect(mock.loadImportScan).toHaveBeenCalledTimes(2);
    // The store still holds the Mac's scan until the Studio answers.
    expect(screen.queryByText("mac-only")).toBeNull();
    mock.state.machine = "local";
  });
});
