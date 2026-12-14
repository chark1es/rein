// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import "@/lib/i18n";
import { setUi } from "@/lib/store/appStore";
import { CommandPalette, preloadDialogs } from "./lazyDialogs";

/*
 * A warmed lazy dialog (its code fetched on idle) must open on its first
 * frame: no pending frame, no Suspense, so the first keystroke after Ctrl+K
 * lands in the field. Only the production preload runs: it awaits the
 * palette's code and the namespaces in DIALOG_NAMESPACES.commandPalette.
 */

beforeAll(() => {
  class ResizeObserverStub {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  Object.defineProperty(window, "ResizeObserver", { writable: true, value: ResizeObserverStub });
  Object.defineProperty(globalThis, "ResizeObserver", {
    writable: true,
    value: ResizeObserverStub,
  });
});

afterEach(() => {
  act(() => setUi({ paletteOpen: false }));
  cleanup();
});

describe("a warmed command palette", () => {
  it("opens straight to its input and returns focus to the composer on close", async () => {
    await preloadDialogs.commandPalette();
    render(
      <>
        <textarea aria-label="Composer" />
        <CommandPalette />
      </>,
    );
    const composer = screen.getByLabelText("Composer");
    composer.focus();

    act(() => setUi({ paletteOpen: true }));
    // The same commit that opens it draws the field: nothing to wait for.
    expect(screen.queryByRole("dialog", { name: "Loading…" })).toBeNull();
    expect(document.querySelector('[aria-busy="true"]')).toBeNull();
    const input = screen.getByRole("combobox");
    await waitFor(() => expect(document.activeElement).toBe(input));

    await act(async () => {
      fireEvent.keyDown(input, { key: "Escape" });
    });
    await waitFor(() => expect(document.activeElement).toBe(composer));
  });
});
