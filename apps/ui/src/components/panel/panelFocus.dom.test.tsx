// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const store = vi.hoisted(() => ({
  ui: {
    previewExpanded: false,
    layout: { panelOpen: true },
  },
}));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({ ui: store.ui }),
  togglePanel: () => {
    store.ui.layout.panelOpen = !store.ui.layout.panelOpen;
  },
}));

import { typeInto } from "@/features/composer/autofocus";
import { pressPanelToggle, usePanelFocusReturn } from "./panelFocus";

function Panel() {
  const ref = useRef<HTMLElement>(null);
  usePanelFocusReturn(ref);
  return (
    <aside ref={ref}>
      <button type="button">Inside</button>
    </aside>
  );
}

const page = (open: boolean, box = true) => (
  <>
    {box ? <textarea aria-label="Box" /> : null}
    <textarea aria-label="Message" />
    <button type="button">Elsewhere</button>
    <button type="button" onClick={pressPanelToggle}>
      Toggle
    </button>
    {open ? <Panel /> : null}
  </>
);
const focus = (name: string) => act(() => screen.getByRole("button", { name }).focus());
const box = () => screen.getByLabelText("Box");
const message = () => screen.getByLabelText("Message");

let waiting = false;
let stop = () => {};
beforeEach(() => {
  waiting = false;
  store.ui.layout.panelOpen = true;
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(pointer: fine)" }));
  stop = typeInto(
    () => message() as HTMLTextAreaElement,
    () => waiting,
  );
});
afterEach(() => {
  stop();
  cleanup();
  vi.unstubAllGlobals();
});

/** Closes the panel the way the store does: the layout first, then the screen. */
async function close(rerender: (ui: React.ReactNode) => void, withBox = true) {
  store.ui.layout.panelOpen = false;
  await act(async () => rerender(page(false, withBox)));
}

describe("closing the right panel", () => {
  it("returns the focus to where it was before it entered the panel", async () => {
    const { rerender } = render(page(true));
    act(() => box().focus());
    focus("Inside");
    await close(rerender);
    expect(document.activeElement).toBe(box());
  });

  it("goes to the message box when that place is gone, but not over an approval", async () => {
    const first = render(page(true));
    act(() => box().focus());
    focus("Inside");
    await close(first.rerender, false);
    expect(document.activeElement).toBe(message());
    first.unmount();

    store.ui.layout.panelOpen = true;
    waiting = true;
    const second = render(page(true));
    act(() => box().focus());
    focus("Inside");
    await close(second.rerender, false);
    expect(document.activeElement).toBe(document.body);
  });

  it("goes to the message box from the button that closed it, not from one that opened it", async () => {
    render(page(false));
    const toggle = screen.getByRole("button", { name: "Toggle" });
    const press = async () => {
      fireEvent.pointerDown(toggle);
      act(() => toggle.focus());
      fireEvent.click(toggle);
      await act(() => new Promise((resolve) => requestAnimationFrame(() => resolve(undefined))));
    };
    await press();
    expect(store.ui.layout.panelOpen).toBe(false);
    expect(document.activeElement).toBe(message());
    await press();
    expect(store.ui.layout.panelOpen).toBe(true);
    expect(document.activeElement).toBe(toggle);
  });

  it("leaves a focus that is not in the panel alone", async () => {
    const { rerender } = render(page(true));
    focus("Inside");
    focus("Elsewhere");
    await close(rerender);
    expect(document.activeElement?.textContent).toBe("Elsewhere");
  });

  it("does nothing when the panel only moved, as when it is maximized", async () => {
    const { rerender } = render(page(true));
    act(() => box().focus());
    focus("Inside");
    await act(async () => rerender(page(false)));
    expect(document.activeElement).toBe(document.body);
    // The maximized one still knows where to go back to.
    rerender(page(true));
    focus("Inside");
    await close(rerender);
    expect(document.activeElement).toBe(box());
  });
});
