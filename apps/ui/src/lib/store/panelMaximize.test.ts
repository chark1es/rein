// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { getState, store, togglePanel, togglePanelMaximized } from "./appStore";

function setPanel(open: boolean, maximized = false): void {
  const state = getState();
  store.setState({
    ...state,
    ui: {
      ...state.ui,
      panelMaximized: maximized,
      layout: { ...state.ui.layout, panelOpen: open },
    },
  });
}

beforeEach(() => {
  window.localStorage.clear();
  setPanel(false);
});

describe("maximize the right panel (ADR-110)", () => {
  it("opens a closed panel and fills the window, then restores it beside the thread", () => {
    togglePanelMaximized();
    expect(getState().ui.layout.panelOpen).toBe(true);
    expect(getState().ui.panelMaximized).toBe(true);

    togglePanelMaximized();
    expect(getState().ui.panelMaximized).toBe(false);
    // Restoring leaves the panel open beside the conversation.
    expect(getState().ui.layout.panelOpen).toBe(true);
  });

  it("maximizes an open panel and ends any expanded preview", () => {
    setPanel(true);
    store.setState({ ...getState(), ui: { ...getState().ui, previewExpanded: true } });
    togglePanelMaximized();
    expect(getState().ui.panelMaximized).toBe(true);
    expect(getState().ui.previewExpanded).toBe(false);
  });

  it("closing the panel also ends the maximized view", () => {
    setPanel(true, true);
    togglePanel();
    expect(getState().ui.layout.panelOpen).toBe(false);
    expect(getState().ui.panelMaximized).toBe(false);
    // Opened again, it sits beside the thread, not over it.
    togglePanel();
    expect(getState().ui.panelMaximized).toBe(false);
  });
});
