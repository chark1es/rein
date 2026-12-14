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
// Settings' code never arrives; the thread extras dialogs' is on its way.
vi.mock("@/components/pages/SettingsPage", () => {
  throw new Error("Failed to fetch dynamically imported module");
});
vi.mock("@/features/threads/ThreadExtrasDialogs", () => new Promise(() => undefined));
vi.mock("@/features/newThread/NewThreadView", () => new Promise(() => undefined));
vi.mock("@/components/thread/ThreadPane", () => new Promise(() => undefined));

import "@/lib/i18n";
import {
  clearThreadLoadStart,
  markThreadLoadStart,
  remainingThreadLoadDelay,
  ThreadLoadingSkeleton,
} from "@/components/thread/ThreadSkeletons";
import { closeSideChatAsk, openSideChatAsk } from "@/features/sideChats/sideChatStore";
import { openMoveThread } from "@/features/threads/extras";
import {
  lazyPane,
  NewThreadView,
  PaneLoadBoundary,
  pageReload,
  SettingsPage,
  ThreadExtrasDialogs,
  ThreadPane,
  UsagePage,
} from "./lazyPanes";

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

describe("screens moved out of the startup bundle", () => {
  it("keeps Settings in its place, with Retry, when its code does not arrive", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    render(<SettingsPage section="hosts" />);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("This screen didn't load");
    expect(screen.getByRole("main", { name: "Settings" })).toBeTruthy();
  });

  it("loads the thread extras only when one is asked for, titled, accessible and focus-trapped while pending", () => {
    render(
      <>
        <button type="button">trigger</button>
        <ThreadExtrasDialogs />
      </>,
    );
    const trigger = screen.getByRole("button", { name: "trigger" });
    trigger.focus();
    expect(screen.queryByRole("dialog")).toBeNull();

    act(() => openMoveThread("t_1"));
    const dialog = screen.getByRole("dialog", { name: "Move to project" });
    expect(dialog.getAttribute("aria-labelledby")).toBeTruthy();
    expect(dialog.querySelector('[aria-busy="true"]')).toBeTruthy();
    expect(dialog.contains(document.activeElement)).toBe(true);

    // Tab and Shift+Tab keep focus strictly inside the pending dialog (never on backdrop or trigger).
    const closeBtn = screen.getByRole("button", { name: "Close" });
    closeBtn.focus();
    fireEvent.keyDown(window, { key: "Tab" });
    expect(dialog.contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(window, { key: "Tab", shiftKey: true });
    expect(dialog.contains(document.activeElement)).toBe(true);

    // Escape closes even when focus is on the backdrop / document body, and returns focus to trigger.
    const backdrop = document.querySelector('[data-slot="pending-modal-backdrop"]') as HTMLElement;
    expect(backdrop).toBeTruthy();
    fireEvent.keyDown(backdrop, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(trigger);

    act(() => openSideChatAsk("t_1"));
    expect(screen.getByRole("dialog", { name: "Ask a side question" })).toBeTruthy();
    act(() => closeSideChatAsk());
  });

  it("presents the pending extras dialog as a bottom sheet at phone width", () => {
    const originalMatchMedia = window.matchMedia;
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: query.includes("max-width"),
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      onchange: null,
      dispatchEvent: vi.fn(),
    }));
    try {
      render(<ThreadExtrasDialogs />);
      act(() => openMoveThread("t_phone"));
      const dialog = screen.getByRole("dialog", { name: "Move to project" });
      expect(dialog.getAttribute("data-presentation")).toBe("sheet");
      expect(dialog.querySelector('[data-slot="sheet-grabber"]')).toBeTruthy();
      fireEvent.keyDown(window, { key: "Escape" });
    } finally {
      window.matchMedia = originalMatchMedia;
    }
  });

  it("renders a hero heading and composer skeleton while NewThreadView loads", () => {
    render(<NewThreadView />);
    const main = screen.getByRole("main");
    expect(main.textContent).toContain("What should we work on?");
    const busy = main.querySelector('[aria-busy="true"]');
    expect(busy).toBeTruthy();
    expect(busy?.querySelectorAll('[data-slot="skeleton"]').length).toBeGreaterThanOrEqual(4);
  });

  it("matches ThreadStream's tool rows and shares the 180 ms delay across code and data loading", () => {
    clearThreadLoadStart("th_shared");
    render(<ThreadPane threadId="th_shared" />);
    const main = screen.getByRole("main");
    // Stream skeleton includes the two 14x14 tool-row icon bars from ThreadStream.
    const toolIcons = [...main.querySelectorAll<HTMLElement>('[data-slot="skeleton"]')].filter(
      (node) => node.style.width === "14px" && node.style.height === "14px",
    );
    expect(toolIcons).toHaveLength(2);

    // After 100 ms of chunk loading, handing off to data loading continues with 80 ms left.
    clearThreadLoadStart("th_delay");
    markThreadLoadStart("th_delay", 1_000);
    expect(remainingThreadLoadDelay("th_delay", 1_100)).toBe(80);
    expect(remainingThreadLoadDelay("th_delay", 1_250)).toBe(0);

    // Rendering the shared skeleton after 250 ms sets animationDelay to 0ms instead of restarting 180ms.
    const nowSpy = vi.spyOn(Date, "now").mockReturnValue(1_250);
    try {
      cleanup();
      render(<ThreadLoadingSkeleton threadId="th_delay" />);
      const busy = document.querySelector<HTMLElement>('[aria-busy="true"]');
      expect(busy?.style.animationDelay).toBe("0ms");
    } finally {
      nowSpy.mockRestore();
      clearThreadLoadStart("th_delay");
      clearThreadLoadStart("th_shared");
    }
  });
});

function Hello() {
  return <p>loaded</p>;
}

function Broken(): never {
  throw new Error("a bug in the screen");
}

describe("Retry on a screen that did not load", () => {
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
