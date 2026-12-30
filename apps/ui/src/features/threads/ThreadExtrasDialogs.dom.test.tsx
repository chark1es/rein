// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";

const mock = vi.hoisted(() => ({
  projects: [] as { host: string; path: string; name: string }[],
  moveThreadToProject: vi.fn(async () => true),
}));

vi.mock("@/features/projects/store", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/projects/store")>()),
  loadProjects: vi.fn(async () => {}),
  // Each computer's list is kept by its key; no computer is in front here.
  useProjects: (selector: (value: unknown) => unknown) =>
    selector({ projects: mock.projects, byMachine: { local: { projects: mock.projects } } }),
}));

vi.mock("./extras", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./extras")>()),
  moveThreadToProject: mock.moveThreadToProject,
}));

import { openMoveThread } from "./extras";
import { ThreadExtrasDialogs } from "./ThreadExtrasDialogs";

await ensureNamespaces(["thread", "dialogs"]);

beforeAll(() => {
  // Radix's select expects pointer-capture APIs jsdom lacks.
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.releasePointerCapture ??= () => {};
  Element.prototype.scrollIntoView ??= () => {};
});

const initial = getState();

afterEach(() => {
  cleanup();
  store.setState(initial);
  mock.moveThreadToProject.mockClear();
});

function seedThread(): void {
  const thread = {
    thread_id: "t_move",
    host: "host_a",
    harness: "claude_code",
    title: "Fix the deploy check",
    workspace_path: "/work/rein",
    chat: false,
  } as unknown as ThreadSummary;
  const state = getState();
  store.setState({ ...state, threads: { t_move: thread } });
}

async function moveTo(name: string): Promise<void> {
  render(<ThreadExtrasDialogs />);
  act(() => openMoveThread("t_move"));
  const trigger = await screen.findByRole("combobox", { name: /Project/ });
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(trigger);
  fireEvent.click(await screen.findByRole("option", { name: new RegExp(name) }));
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Move" }));
  });
}

describe("Move to project's undo", () => {
  it("does not offer a project on another computer that happens to share the path", async () => {
    seedThread();
    mock.projects = [
      { host: "host_b", path: "/work/rein", name: "rein on the laptop" },
      { host: "host_a", path: "/work/site", name: "site" },
    ];
    await moveTo("site");
    expect(mock.moveThreadToProject).toHaveBeenCalledWith("t_move", "/work/site", {
      undoTo: null,
    });
  });

  it("moves back to the thread's project on its own computer", async () => {
    seedThread();
    mock.projects = [
      { host: "host_a", path: "/work/rein", name: "rein" },
      { host: "host_a", path: "/work/site", name: "site" },
    ];
    await moveTo("site");
    expect(mock.moveThreadToProject).toHaveBeenCalledWith("t_move", "/work/site", {
      undoTo: "/work/rein",
    });
  });
});
