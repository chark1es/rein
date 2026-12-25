// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Store = typeof import("./appStore");

/** One window of the app: its own copy of the store over the shared storage. */
async function openWindow(): Promise<Store> {
  vi.resetModules();
  return import("./appStore");
}

const layoutOf = (store: Store) => store.getState().ui.layout;

beforeEach(() => {
  window.localStorage.clear();
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("the layout with two windows open (ADR-261)", () => {
  it("keeps each window's folders and widths", async () => {
    const a = await openWindow();
    const b = await openWindow();
    a.toggleProject("orion:/one");
    a.toggleSidebar();
    b.setPanelWidth(500);
    b.toggleProject("orion:/two");
    // Each window still shows its own choices.
    expect(layoutOf(b).sidebarOpen).toBe(true);
    expect(layoutOf(b).closedProjects["orion:/one"]).toBeUndefined();

    const next = layoutOf(await openWindow());
    expect(next.closedProjects).toMatchObject({ "orion:/one": true, "orion:/two": true });
    expect(next.panelWidth).toBe(500);
    expect(next.sidebarOpen).toBe(false);
  });

  it("opens a folder another window's copy still has closed", async () => {
    const a = await openWindow();
    a.toggleProject("orion:/one");
    const b = await openWindow();
    a.toggleProject("orion:/one");
    b.setSidebarWidth(300);
    vi.runAllTimers();
    const next = layoutOf(await openWindow());
    expect(next.closedProjects["orion:/one"]).toBeUndefined();
    expect(next.sidebarWidth).toBe(300);
  });

  it("saves a dragged pane once it rests, or when the window goes", async () => {
    const app = await openWindow();
    const write = vi.spyOn(Storage.prototype, "setItem");
    const writes = () => write.mock.calls.filter(([key]) => key === "rein.layout").length;
    for (let step = 0; step < 50; step += 1) {
      app.setSidebarWidth(300 + step);
      vi.advanceTimersByTime(16);
    }
    expect(layoutOf(app).sidebarWidth).toBe(349);
    expect(writes()).toBe(0);
    vi.advanceTimersByTime(1_000);
    expect(writes()).toBe(1);

    app.setSidebarWidth(260);
    window.dispatchEvent(new Event("pagehide"));
    vi.advanceTimersByTime(1_000);
    expect(writes()).toBe(2);
    expect(layoutOf(await openWindow()).sidebarWidth).toBe(260);
  });
});
