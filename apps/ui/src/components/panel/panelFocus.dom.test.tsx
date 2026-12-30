// @vitest-environment jsdom

import { act, cleanup, render, screen } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const store = vi.hoisted(() => ({
  ui: {
    route: { kind: "thread" },
    previewExpanded: false,
    layout: { panelOpen: true, view: "thread" },
  },
  composer: vi.fn(),
}));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({ ui: store.ui }),
  requestComposerFocus: store.composer,
}));

import { usePanelFocusReturn } from "./panelFocus";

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
    <button type="button">Elsewhere</button>
    {open ? <Panel /> : null}
  </>
);
const focus = (name: string) => act(() => screen.getByRole("button", { name }).focus());
const box = () => screen.getByLabelText("Box");

beforeEach(() => {
  store.composer.mockReset();
  store.ui.layout.panelOpen = true;
});
afterEach(cleanup);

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
    expect(store.composer).not.toHaveBeenCalled();
  });

  it("asks for the message box when that place is gone", async () => {
    const { rerender } = render(page(true));
    act(() => box().focus());
    focus("Inside");
    await close(rerender, false);
    expect(store.composer).toHaveBeenCalledTimes(1);
  });

  it("leaves a focus that is not in the panel alone", async () => {
    const { rerender } = render(page(true));
    focus("Inside");
    focus("Elsewhere");
    await close(rerender);
    expect(document.activeElement?.textContent).toBe("Elsewhere");
    expect(store.composer).not.toHaveBeenCalled();
  });

  it("does nothing when the panel only moved, as when it is maximized", async () => {
    const { rerender } = render(page(true));
    act(() => box().focus());
    focus("Inside");
    await act(async () => rerender(page(false)));
    expect(document.activeElement).toBe(document.body);
    expect(store.composer).not.toHaveBeenCalled();
    // The maximized one still knows where to go back to.
    rerender(page(true));
    focus("Inside");
    await close(rerender);
    expect(document.activeElement).toBe(box());
  });
});
