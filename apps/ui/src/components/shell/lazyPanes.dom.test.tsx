// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { Component, type ReactNode, Suspense } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

/*
 * Screens loaded on first use (ADR-114): while their code arrives they show a
 * placeholder shaped like them, and when it does not arrive (a deploy renamed
 * it, or the device is offline) the screen says so and offers Retry, instead
 * of the whole app unmounting.
 */

// Usage's code never arrives; the editor's is still on its way.
vi.mock("@/features/usage/UsagePage", () => {
  throw new Error("Failed to fetch dynamically imported module");
});
vi.mock("@/features/ide/IdePane", () => new Promise(() => undefined));

import "@/lib/i18n";
import { lazyPane, PaneLoadBoundary, pageReload, UsagePage } from "./lazyPanes";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("a screen loaded on first use", () => {
  it("says it did not load, with Retry, when its code does not arrive", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    render(<UsagePage />);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("This screen didn't load");
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    // It keeps its place in the shell, named as the screen it stands for.
    expect(screen.getByRole("main", { name: "Usage" })).toBeTruthy();
  });

  it("draws a placeholder shaped like the screen while its code arrives", async () => {
    const { IdePane } = await import("./lazyPanes");
    render(<IdePane />);
    const main = screen.getByRole("main", { name: "IDE" });
    // Bars, not an empty pane; they show after the shared 180 ms wait.
    const busy = main.querySelector('[aria-busy="true"]');
    expect(busy?.classList.contains("q-skel-wait")).toBe(true);
    expect(busy?.querySelectorAll('[data-slot="skeleton"]').length).toBeGreaterThan(3);
  });
});

describe("Retry on a screen that did not load", () => {
  function Hello() {
    return <p>loaded</p>;
  }

  function mount(load: () => Promise<typeof Hello | undefined>) {
    const pane = lazyPane(load);
    render(
      <PaneLoadBoundary
        retry={pane.retry}
        failed={(retry) => (
          <button type="button" onClick={retry}>
            retry
          </button>
        )}
      >
        {(attempt) => (
          <Suspense key={attempt} fallback={null}>
            <pane.current />
          </Suspense>
        )}
      </PaneLoadBoundary>,
    );
  }

  it("imports again and draws the screen when the code arrives this time", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const reload = vi.spyOn(pageReload, "run").mockImplementation(() => undefined);
    let fail = true;
    mount(async () => {
      if (fail) throw new Error("offline");
      return Hello;
    });
    const retry = await screen.findByRole("button", { name: "retry" });
    expect(screen.queryByText("loaded")).toBeNull();
    // Back online.
    fail = false;
    fireEvent.click(retry);
    expect(await screen.findByText("loaded")).toBeTruthy();
    expect(reload).not.toHaveBeenCalled();
  });

  it("loads the page again when importing again fails too", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const reload = vi.spyOn(pageReload, "run").mockImplementation(() => undefined);
    // Vite hands back nothing for a chunk it is already reloading for.
    mount(async () => undefined);
    fireEvent.click(await screen.findByRole("button", { name: "retry" }));
    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
  });

  it("leaves any other failure to the boundary above", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    function Broken(): never {
      throw new Error("a bug in the screen");
    }
    const pane = lazyPane(async () => Broken);
    const caught: unknown[] = [];
    await act(async () => {
      render(
        <Outer onError={(error) => caught.push(error)}>
          <PaneLoadBoundary retry={pane.retry} failed={() => <p>load failed</p>}>
            {() => (
              <Suspense fallback={null}>
                <pane.current />
              </Suspense>
            )}
          </PaneLoadBoundary>
        </Outer>,
      );
    });
    await waitFor(() => expect(caught).toHaveLength(1));
    expect(screen.queryByText("load failed")).toBeNull();
    expect((caught[0] as Error).message).toBe("a bug in the screen");
  });
});

class Outer extends Component<
  { onError: (error: unknown) => void; children: ReactNode },
  { failed: boolean }
> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override componentDidCatch(error: unknown) {
    this.props.onError(error);
  }
  override render() {
    return this.state.failed ? <p>outer caught it</p> : this.props.children;
  }
}
