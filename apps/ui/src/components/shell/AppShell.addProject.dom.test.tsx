// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

/** Add project fails to draw while `broken.on` is true. */
const broken = vi.hoisted(() => ({ on: true }));
vi.mock("@/components/shell/lazyDialogs", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/components/shell/lazyDialogs")>();
  const { useApp } = await import("@/lib/store/appStore");
  return {
    ...actual,
    AddProjectDialog: () => {
      const open = useApp((state) => state.ui.addProjectOpen);
      if (open && broken.on) throw new TypeError("Cannot read properties of undefined");
      return open ? <div data-testid="add-project">Add project</div> : null;
    },
  };
});

import { resetRenderHealthForTests } from "@/lib/renderHealth";
import { getState, openAddProject, store } from "@/lib/store/appStore";
import { AddProjectRegion } from "./AppShell";
import { resetHiddenToastsForTests } from "./ErrorBoundaries";

const initial = getState();
afterEach(() => {
  cleanup();
  store.setState(initial);
  broken.on = true;
  resetRenderHealthForTests();
  resetHiddenToastsForTests();
  vi.restoreAllMocks();
});

describe("Add project's boundary", () => {
  it("closes the normal way on a failure and draws afresh on the next opening", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    render(<AddProjectRegion />);
    await act(async () => openAddProject());
    // The failure ran the normal close: nothing waits on an invisible dialog.
    expect(getState().ui.addProjectOpen).toBe(false);
    expect(screen.queryByTestId("add-project")).toBeNull();

    broken.on = false;
    await act(async () => openAddProject());
    expect(getState().ui.addProjectOpen).toBe(true);
    expect(screen.getByTestId("add-project")).toBeTruthy();
  });
});
