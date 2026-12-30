// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { Component, type ReactNode } from "react";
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
vi.mock("@/features/mcp/McpPage", () => ({ McpPage: () => <p>servers page</p> }));
vi.mock("@/features/skills/SkillsPage", () => ({ SkillsPage: () => <p>skills page</p> }));

/** Set by a test whose texts do not arrive. */
const texts = vi.hoisted(() => ({ load: null as (() => Promise<void>[]) | null }));
vi.mock("@/lib/i18n", async (original) => {
  const actual = await original<typeof import("@/lib/i18n")>();
  return {
    ...actual,
    namespaceLoads: (names: Parameters<typeof actual.namespaceLoads>[0]) =>
      texts.load?.() ?? actual.namespaceLoads(names),
  };
});

import "@/lib/i18n";
import {
  ThreadLoadClockProvider,
  ThreadLoadingSkeleton,
  ThreadLoadingStream,
} from "@/components/thread/ThreadSkeletons";
import { closeSideChatAsk, openSideChatAsk } from "@/features/sideChats/sideChatStore";
import { openMoveThread } from "@/features/threads/extras";
import { askToRunSetup } from "@/features/worktrees/worktreeSetup";
import { recoverFromStaleChunks } from "@/lib/platform/staleChunks";
import {
  LibraryPage,
  LoadedPane,
  lazyPane,
  NewThreadView,
  PaneLoadBoundary,
  pageReload,
  SettingsPage,
  ThreadExtrasDialogs,
  ThreadPane,
  UsagePage,
  warmOn,
} from "./lazyPanes";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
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

    // Run setup… is in the row's menu too, with no pane of that thread open.
    act(() => askToRunSetup("t_1"));
    expect(screen.getByRole("dialog", { name: "Run this fork’s setup?" })).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();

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

  it("matches ThreadStream's tool rows while the thread's code loads", () => {
    render(<ThreadPane threadId="th_shared" />);
    const main = screen.getByRole("main");
    // Stream skeleton includes the two 14x14 tool-row icon bars from ThreadStream.
    const toolIcons = [...main.querySelectorAll<HTMLElement>('[data-slot="skeleton"]')].filter(
      (node) => node.style.width === "14px" && node.style.height === "14px",
    );
    expect(toolIcons).toHaveLength(2);
  });
});

describe("the thread skeleton's reveal delay", () => {
  const busyDelay = () =>
    document.querySelector<HTMLElement>('[aria-busy="true"]')?.style.animationDelay ?? null;
  let now = 0;
  const clock = () => vi.spyOn(Date, "now").mockImplementation(() => now);

  it("continues the delay when the code's placeholder hands off to the data's", () => {
    clock();
    now = 1_000;
    const { rerender } = render(
      <ThreadLoadClockProvider>
        <ThreadLoadingSkeleton threadId="th_a" />
      </ThreadLoadClockProvider>,
    );
    // The default 180 ms needs no inline delay.
    expect(busyDelay()).toBe("");
    now = 1_100;
    rerender(
      <ThreadLoadClockProvider>
        <ThreadLoadingStream threadId="th_a" />
      </ThreadLoadClockProvider>,
    );
    expect(busyDelay()).toBe("80ms");
  });

  it("keeps the delay it mounted with when the view re-renders mid-load", () => {
    clock();
    now = 1_000;
    const view = (tick: number) => (
      <ThreadLoadClockProvider>
        <ThreadLoadingSkeleton threadId="th_b" />
        <span data-tick={tick} />
      </ThreadLoadClockProvider>
    );
    const { rerender } = render(view(0));
    expect(busyDelay()).toBe("");
    // 150 ms in, a store update re-renders: the delay must not shrink to 30 ms
    // (the CSS animation started at mount, so it would show at once).
    now = 1_150;
    rerender(view(1));
    expect(busyDelay()).toBe("");
  });

  it("waits the full delay again after leaving a thread mid-load and coming back", () => {
    clock();
    now = 1_000;
    render(<ThreadPane threadId="th_c" />);
    expect(busyDelay()).toBe("");
    now = 1_100;
    cleanup();
    now = 1_150;
    render(<ThreadPane threadId="th_c" />);
    expect(busyDelay()).toBe("");
  });

  it("waits the full delay for a different thread in the same view", () => {
    clock();
    now = 1_000;
    const { rerender } = render(<ThreadPane threadId="th_d" />);
    now = 1_150;
    rerender(<ThreadPane threadId="th_e" />);
    expect(busyDelay()).toBe("");
  });
});

function Hello() {
  return <p>loaded</p>;
}

function Broken(): never {
  throw new Error("a bug in the screen");
}

describe("two screens shown one after the other in the same place", () => {
  it("opens Skills for the first time after MCP servers was opened twice", async () => {
    const servers = render(<LibraryPage path="/library" />);
    await screen.findByText("servers page");
    servers.unmount();
    // Its code is in by now: it draws at once. Skills has not been asked for yet.
    const view = render(<LibraryPage path="/library" />);
    expect(screen.getByText("servers page")).toBeTruthy();
    view.rerender(<LibraryPage path="/library/skills" />);
    expect(await screen.findByText("skills page")).toBeTruthy();
  });

  it("loads the next pane given to it, and forgets the last one's failure", async () => {
    const first = lazyPane(async () => Hello);
    await first.preload();
    const second = lazyPane(async () => () => <p>second</p>);
    const show = (pane: typeof first) => (
      <LoadedPane pane={pane} props={{}} fallback={<p>arriving</p>} />
    );
    const view = render(show(first));
    expect(screen.getByText("loaded")).toBeTruthy();
    view.rerender(show(second));
    expect(await screen.findByText("second")).toBeTruthy();
  });
});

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
          <LoadedPane key={attempt} pane={pane} props={{}} fallback={<p>arriving</p>} />
        )}
      </PaneLoadBoundary>,
    );
  }

  it("draws the screen as soon as its code is there, not 300 ms after its skeleton", async () => {
    // React keeps a Suspense fallback it has shown for at least 300 ms, so
    // the screen must not come out of one (ADR-299).
    const started = performance.now();
    mount(() => new Promise((resolve) => setTimeout(() => resolve(Hello), 20)));
    expect(screen.getByText("arriving")).toBeTruthy();
    await screen.findByText("loaded", undefined, { interval: 5 });
    expect(performance.now() - started).toBeLessThan(250);
    expect(screen.queryByText("arriving")).toBeNull();
  });

  it("draws a screen whose code is already in on its first render", async () => {
    const pane = lazyPane(async () => Hello);
    await pane.preload();
    render(<LoadedPane pane={pane} props={{}} fallback={<p>arriving</p>} />);
    expect(screen.getByText("loaded")).toBeTruthy();
  });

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

  it("reloads for no text of a screen that was only fetched ahead", async () => {
    // Its code fails first, its texts later, each telling the window as Vite does.
    const reload = vi.fn();
    const host = {
      addEventListener: window.addEventListener.bind(window),
      removeEventListener: window.removeEventListener.bind(window),
      sessionStorage: window.sessionStorage,
      location: { reload },
    };
    window.sessionStorage.clear();
    const stop = recoverFromStaleChunks(host);
    const fail = async (after: number) => {
      await new Promise((resolve) => setTimeout(resolve, after));
      const error = new Error("404");
      window.dispatchEvent(
        Object.assign(new Event("vite:preloadError", { cancelable: true }), { payload: error }),
      );
      throw error;
    };
    texts.load = () => [fail(20)];
    const pane = lazyPane(() => fail(0) as Promise<never>, ["ide"]);
    await expect(pane.preload()).rejects.toThrow("404");
    await new Promise((resolve) => setTimeout(resolve, 40));
    expect(reload).not.toHaveBeenCalled();
    // Opened, the same is worth one.
    await expect(pane.retry()).rejects.toThrow("404");
    await new Promise((resolve) => setTimeout(resolve, 40));
    expect(reload).toHaveBeenCalledTimes(1);
    texts.load = null;
    stop();
  });

  it("leaves any other failure to the boundary above", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const pane = lazyPane(async () => Broken);
    const caught: unknown[] = [];
    await act(async () => {
      render(
        <Outer onError={(error) => caught.push(error)}>
          <PaneLoadBoundary retry={pane.retry} failed={() => <p>load failed</p>}>
            {() => <LoadedPane pane={pane} props={{}} fallback={null} />}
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

describe("warming a screen from the control that opens it", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("loads the code when a pointer or the focus reaches it, and survives a failure", async () => {
    const preload = vi.fn(async () => {
      throw new Error("offline");
    });
    const warm = warmOn(preload);
    warm.onPointerEnter();
    warm.onFocus();
    await Promise.resolve();
    expect(preload).toHaveBeenCalledTimes(2);
  });

  it("loads nothing ahead of a press for someone who saves data", () => {
    vi.stubGlobal("navigator", { connection: { saveData: true } });
    const preload = vi.fn(async () => undefined);
    warmOn(preload).onPointerEnter();
    expect(preload).not.toHaveBeenCalled();
  });
});
