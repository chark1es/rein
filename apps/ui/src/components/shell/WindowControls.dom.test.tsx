// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import "@/lib/i18n";
import { WindowControls } from "./WindowControls";

type Listener = (message: { payload: unknown }) => void;

/** The Windows desktop shell's IPC, with a window that can be maximized. */
function stubWindowsShell() {
  const calls: string[] = [];
  const callbacks = new Map<number, Listener>();
  const resize: Listener[] = [];
  let maximized = false;
  let next = 1;
  vi.stubGlobal("__TAURI_INTERNALS__", {
    transformCallback(callback: Listener) {
      const id = next++;
      callbacks.set(id, callback);
      return id;
    },
    async invoke(command: string, args?: { event?: string; handler?: number }) {
      calls.push(command);
      if (command === "plugin:event|listen") {
        const callback = callbacks.get(args?.handler ?? -1);
        if (args?.event === "tauri://resize" && callback) resize.push(callback);
        return 7;
      }
      if (command === "plugin:window|is_maximized") return maximized;
      return null;
    },
  });
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
  );
  return {
    calls,
    /** The OS maximizes or restores the window; Tauri reports the new size. */
    async setMaximized(value: boolean) {
      maximized = value;
      await act(async () => {
        for (const listener of resize) listener({ payload: { width: 1, height: 1 } });
      });
    },
  };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("WindowControls", () => {
  it("renders nothing outside the custom frame", () => {
    const { container } = render(<WindowControls />);
    expect(container.innerHTML).toBe("");
    expect(screen.queryByRole("button", { name: "Close" })).toBeNull();
  });

  it("renders nothing in the desktop shell on macOS", () => {
    stubWindowsShell();
    vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Macintosh)");
    const { container } = render(<WindowControls />);
    expect(container.innerHTML).toBe("");
  });

  it("offers them on Linux too", async () => {
    stubWindowsShell();
    vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (X11; Linux x86_64)");
    render(<WindowControls />);
    await act(async () => undefined);
    expect(screen.getByRole("group", { name: "Window" })).toBeTruthy();
  });

  it("offers minimize, maximize and close on Windows", async () => {
    const shell = stubWindowsShell();
    render(<WindowControls />);
    await act(async () => undefined);
    expect(screen.getByRole("group", { name: "Window" })).toBeTruthy();
    const names = screen.getAllByRole("button").map((button) => button.getAttribute("aria-label"));
    expect(names).toEqual(["Minimize", "Maximize", "Close"]);

    fireEvent.click(screen.getByRole("button", { name: "Minimize" }));
    fireEvent.click(screen.getByRole("button", { name: "Maximize" }));
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(shell.calls).toEqual(
      expect.arrayContaining([
        "plugin:window|minimize",
        "plugin:window|toggle_maximize",
        "plugin:window|close",
      ]),
    );
  });

  it("turns maximize into restore while the window is maximized", async () => {
    const shell = stubWindowsShell();
    render(<WindowControls />);
    await act(async () => undefined);
    const toggle = () => screen.getAllByRole("button")[1] as HTMLElement;
    expect(toggle().getAttribute("aria-label")).toBe("Maximize");
    expect(toggle().querySelector('[data-glyph="maximize"]')).not.toBeNull();

    await shell.setMaximized(true);
    expect(toggle().getAttribute("aria-label")).toBe("Restore");
    expect(toggle().querySelector('[data-glyph="restore"]')).not.toBeNull();

    await shell.setMaximized(false);
    expect(toggle().getAttribute("aria-label")).toBe("Maximize");
    expect(toggle().querySelector('[data-glyph="maximize"]')).not.toBeNull();
  });

  it("dims while the window is inactive", async () => {
    stubWindowsShell();
    render(<WindowControls />);
    await act(async () => undefined);
    const group = screen.getByRole("group", { name: "Window" });
    act(() => {
      window.dispatchEvent(new Event("blur"));
    });
    expect(group.hasAttribute("data-inactive")).toBe(true);
    act(() => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(group.hasAttribute("data-inactive")).toBe(false);
  });

  it("opens the snap-layout menu after resting on maximize on Windows", async () => {
    vi.useFakeTimers();
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const shell = stubWindowsShell();
    render(<WindowControls />);
    await act(async () => undefined);
    const maximize = screen.getByRole("button", { name: "Maximize" });
    fireEvent.pointerEnter(maximize, { buttons: 0 });
    await act(async () => {
      vi.advanceTimersByTime(500);
    });
    expect(shell.calls.filter((command) => command === "window_snap_layouts")).toHaveLength(1);
    // A press before the rest is over cancels it.
    fireEvent.pointerLeave(maximize);
    fireEvent.pointerEnter(maximize, { buttons: 0 });
    fireEvent.pointerDown(maximize);
    await act(async () => {
      vi.advanceTimersByTime(800);
    });
    expect(shell.calls.filter((command) => command === "window_snap_layouts")).toHaveLength(1);
    vi.useRealTimers();
  });

  it("does not open a snap menu on Linux", async () => {
    vi.useFakeTimers();
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const shell = stubWindowsShell();
    vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (X11; Linux x86_64)");
    render(<WindowControls />);
    await act(async () => undefined);
    fireEvent.pointerEnter(screen.getByRole("button", { name: "Maximize" }), { buttons: 0 });
    await act(async () => {
      vi.advanceTimersByTime(800);
    });
    expect(shell.calls).not.toContain("window_snap_layouts");
    vi.useRealTimers();
  });

  it("stops listening when it goes", async () => {
    const shell = stubWindowsShell();
    const { unmount } = render(<WindowControls />);
    await act(async () => undefined);
    unmount();
    await act(async () => undefined);
    expect(shell.calls).toContain("plugin:event|unlisten");
  });

  it("hides the separator over a headerless pane, and follows the pane as it changes", async () => {
    stubWindowsShell();
    // AppShell's pane host, as the desktop renders it beside the controls.
    const app = document.createElement("div");
    app.className = "q-app";
    app.innerHTML =
      '<div class="q-pane-host"><main class="q-main"><div class="q-page"></div></main></div>';
    document.body.appendChild(app);
    try {
      render(<WindowControls />);
      await act(async () => undefined);
      const controls = screen.getByRole("group", { name: "Window" });
      expect(controls.hasAttribute("data-bare-pane")).toBe(true);

      // A thread opens in the same pane: its header comes first.
      const pane = app.querySelector(".q-main");
      await act(async () => {
        pane?.replaceChildren(
          Object.assign(document.createElement("header"), { className: "q-th-head" }),
        );
      });
      expect(controls.hasAttribute("data-bare-pane")).toBe(false);

      // The pane itself is swapped for a headerless one (Settings).
      await act(async () => {
        const settings = document.createElement("main");
        settings.className = "q-main";
        settings.innerHTML = '<div class="q-page"></div>';
        pane?.replaceWith(settings);
      });
      expect(controls.hasAttribute("data-bare-pane")).toBe(true);

      // Text streaming deep inside the pane changes nothing.
      await act(async () => {
        app.querySelector(".q-page")?.append(document.createElement("p"));
      });
      expect(controls.hasAttribute("data-bare-pane")).toBe(true);
    } finally {
      app.remove();
    }
  });

  it("never watches the pane's subtree, so streamed text never wakes it", async () => {
    stubWindowsShell();
    const app = document.createElement("div");
    app.className = "q-app";
    app.innerHTML =
      '<div class="q-pane-host"><main class="q-main"><div class="q-page"></div></main></div>';
    document.body.appendChild(app);
    const observe = vi.spyOn(MutationObserver.prototype, "observe");
    try {
      render(<WindowControls />);
      await act(async () => undefined);
      // A pane swap re-targets the pane observer.
      await act(async () => {
        const thread = document.createElement("main");
        thread.className = "q-main";
        thread.innerHTML = '<header class="q-th-head"></header><div class="q-th-body"></div>';
        app.querySelector(".q-main")?.replaceWith(thread);
      });
      const watched = observe.mock.calls.filter(
        ([target]) =>
          target === app.querySelector(".q-pane-host") || target === app.querySelector(".q-main"),
      );
      expect(watched.length).toBeGreaterThanOrEqual(2);
      for (const [target, options] of observe.mock.calls) {
        if (!app.contains(target as Node)) continue;
        expect(options?.subtree, (target as Element).className).toBeFalsy();
        expect(options?.characterData, (target as Element).className).toBeFalsy();
      }
    } finally {
      observe.mockRestore();
      app.remove();
    }
  });
});
