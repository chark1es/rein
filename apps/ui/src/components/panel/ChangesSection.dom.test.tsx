// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { FsTurnFile, ThreadSummary, TurnId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { ChangesSection } from "./ChangesSection";
import type { PanelChanges } from "./usePanelChanges";

const thread = {
  thread_id: "t1",
  title: "Fix the build",
  host: "h1",
  harness: "claude_code",
  workspace_path: "/w",
  last_activity: "2026-12-18T10:00:00Z",
} as ThreadSummary;

const modified: FsTurnFile = {
  path: "src/edited.ts",
  added: 1,
  removed: 1,
  before_etag: "e-before",
  after_etag: "e-now",
  baseline: "present",
};
/** Created by the turn, with no File rewind checkpoint to prove it. */
const created: FsTurnFile = {
  path: "src/created.ts",
  added: 3,
  removed: 0,
  before_etag: null,
  after_etag: "e-new",
  baseline: "unavailable",
};

function panel(files: FsTurnFile[], planRevert = vi.fn(() => null)): PanelChanges {
  return {
    turns: [{ id: "turn_1" as TurnId, label: "Turn 1" }],
    turnId: "turn_1" as TurnId,
    selectTurn: () => undefined,
    mode: "agent",
    setMode: () => undefined,
    changes: { thread_id: "t1", turn_id: "turn_1", files, complete: true, note: null },
    diffs: {},
    loading: false,
    diffsLoading: false,
    near: new Set(),
    showNear: () => undefined,
    error: null,
    added: 0,
    removed: 0,
    actionable: true,
    planRevert,
    runRevert: async () => undefined,
    reload: () => undefined,
  };
}

let root: Root | null = null;
let container = document.createElement("div");

async function render(changes: PanelChanges) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root?.render(<ChangesSection thread={thread} changes={changes} ide />));
  return container;
}

const revertButton = (name: string) =>
  container.querySelector<HTMLButtonElement>(`button[aria-label="Revert ${name}"]`);
const revertAll = () =>
  [...container.querySelectorAll("button")].find((button) => button.textContent === "Revert all…");

beforeAll(async () => {
  await ensureNamespaces(["thread", "common"]);
});

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
});

describe("Changes Revert buttons", () => {
  it("turns off Revert for a file it cannot undo, says why, and keeps the rest", async () => {
    const planRevert = vi.fn(() => null);
    await render(panel([modified, created], planRevert));
    const blocked = revertButton("created.ts");
    expect(blocked?.getAttribute("aria-disabled")).toBe("true");
    expect(blocked?.getAttribute("aria-description")).toContain("no copy of this file");
    act(() => blocked?.click());
    expect(planRevert).not.toHaveBeenCalled();
    const allowed = revertButton("edited.ts");
    expect(allowed?.getAttribute("aria-disabled")).toBeNull();
    act(() => allowed?.click());
    expect(planRevert).toHaveBeenCalledWith("src/edited.ts");
    expect(revertAll()?.disabled).toBe(false);
    expect(container.textContent).toContain("1 file can’t be reverted here");
  });

  it("turns off Revert all when no listed file qualifies", async () => {
    await render(panel([created, { ...created, path: "src/late.ts", before_etag: "e" }]));
    expect(revertAll()?.disabled).toBe(true);
    expect(container.textContent).toContain("Revert can’t undo these files");
  });

  it("says to update rein, not to turn on Labs, when the daemon is too old", async () => {
    const old = (file: FsTurnFile): FsTurnFile => {
      const { baseline: _, ...rest } = file;
      return rest as FsTurnFile;
    };
    await render(panel([old(modified), old(created)]));
    expect(revertAll()?.disabled).toBe(true);
    expect(revertButton("edited.ts")?.getAttribute("aria-disabled")).toBe("true");
    expect(container.textContent).toContain("This computer runs an older rein");
    expect(container.textContent).not.toContain("no copy");
    expect(container.textContent).not.toContain("Labs");
  });

  it("keeps each reason accurate when old-daemon and no-copy files are mixed", async () => {
    const { baseline: _, ...legacy } = { ...modified, path: "src/legacy.ts" };
    await render(panel([modified, created, legacy as FsTurnFile]));
    expect(revertAll()?.disabled).toBe(false);
    expect(container.textContent).toContain("1 file can’t be reverted here");
    expect(container.textContent).toContain(
      "1 more file can’t be reverted until you update rein on this computer",
    );
  });
});
