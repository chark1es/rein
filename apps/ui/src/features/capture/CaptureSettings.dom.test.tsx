// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import {
  applyRebind,
  globalShortcut,
  resetAllBindings,
  setGlobalShortcut,
} from "@/lib/keybindings";
import type { CaptureStatus, WindowCaptureBridge } from "@/lib/platform/windowCapture";

await ensureNamespaces(["settings", "commands"]);

const shell = vi.hoisted(() => ({ bridge: null as WindowCaptureBridge | null }));

vi.mock("@/lib/platform/windowCapture", async (original) => ({
  ...(await original<typeof import("@/lib/platform/windowCapture")>()),
  windowCaptureBridge: async () => shell.bridge,
}));

const { CaptureSettings } = await import("./CaptureSettings");

function status(patch: Partial<CaptureStatus> = {}): CaptureStatus {
  return {
    platform: "macos",
    supported: true,
    settings: { enabled: false, include_app_text: false, shortcut: "mod+shift+alt+c" },
    registrar: "system",
    shortcut_error: null,
    screen_recording: "denied",
    accessibility: "denied",
    ...patch,
  };
}

function fakeBridge(initial: CaptureStatus) {
  let current = initial;
  const statusListeners = new Set<() => void>();
  const bridge = {
    /** Changes what the shell reports and tells the page, as the portal does. */
    shellSays(next: CaptureStatus) {
      current = next;
      for (const listener of statusListeners) listener();
    },
    replaceStatus(next: CaptureStatus) {
      current = next;
    },
    onStatus: vi.fn(async (listener: () => void) => {
      statusListeners.add(listener);
      return () => statusListeners.delete(listener);
    }),
    status: vi.fn(async () => current),
    set: vi.fn(async (settings: CaptureStatus["settings"]) => {
      current = { ...current, settings };
      return current;
    }),
    request: vi.fn(async (kind: string) => {
      current =
        kind === "screen_recording"
          ? { ...current, screen_recording: "granted" }
          : { ...current, accessibility: "granted" };
      return current;
    }),
    openSettings: vi.fn(async () => undefined),
    take: vi.fn(),
    image: vi.fn(),
    listen: vi.fn(),
  };
  shell.bridge = bridge as unknown as WindowCaptureBridge;
  return bridge;
}

/** The page hears the shell only once it listens, which can be after its first status is shown. */
const listening = (bridge: ReturnType<typeof fakeBridge>) =>
  waitFor(() => expect(bridge.onStatus).toHaveBeenCalled());

afterEach(() => {
  cleanup();
  shell.bridge = null;
  resetAllBindings();
  setGlobalShortcut(null);
});

describe("Settings → Window capture", () => {
  it("says plainly that it is the desktop app's, outside it", async () => {
    render(<CaptureSettings />);
    expect(await screen.findByText(/Window capture is part of the rein desktop app/)).toBeTruthy();
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("shows macOS permissions and asks for one", async () => {
    const bridge = fakeBridge(status());
    render(<CaptureSettings />);
    expect(await screen.findByText("Screen Recording")).toBeTruthy();
    expect(screen.getByText("Needed only for app text.")).toBeTruthy();
    const [allowScreen] = screen.getAllByRole("button", { name: "Allow…" });
    fireEvent.click(allowScreen as HTMLElement);
    await waitFor(() => expect(bridge.request).toHaveBeenCalledWith("screen_recording"));
    expect(await screen.findByText("Allowed. rein can capture windows.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Open System Settings" }));
    expect(bridge.openSettings).toHaveBeenCalledWith("accessibility");
  });

  it("turns capture on with the portal's label", async () => {
    const bridge = fakeBridge(status());
    render(<CaptureSettings />);
    const toggle = await screen.findByRole("switch", { name: "Capture windows" });
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(bridge.set).toHaveBeenCalledWith(
        { enabled: true, include_app_text: false, shortcut: "mod+shift+alt+c" },
        "Capture a window into rein",
      ),
    );
  });

  it("records a new shortcut and refuses one rein already uses", async () => {
    const bridge = fakeBridge(status({ settings: { ...status().settings, enabled: true } }));
    render(<CaptureSettings />);
    const button = await screen.findByRole("button", {
      name: /Change the window capture shortcut/,
    });
    fireEvent.click(button);
    act(() => {
      window.dispatchEvent(
        new KeyboardEvent("keydown", { key: "m", code: "KeyM", ctrlKey: true, altKey: true }),
      );
    });
    expect((await screen.findByRole("alert")).textContent).toMatch(/already uses this shortcut/);
    expect(bridge.set).not.toHaveBeenCalled();
    act(() => {
      window.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "K",
          code: "KeyK",
          ctrlKey: true,
          altKey: true,
          shiftKey: true,
        }),
      );
    });
    await waitFor(() =>
      expect(bridge.set).toHaveBeenCalledWith(
        expect.objectContaining({ shortcut: "mod+shift+alt+k" }),
        expect.any(String),
      ),
    );
  });

  it("says when another app holds the shortcut", async () => {
    fakeBridge(
      status({ settings: { ...status().settings, enabled: true }, shortcut_error: "taken" }),
    );
    render(<CaptureSettings />);
    expect((await screen.findByRole("alert")).textContent).toBe(
      "Another app already uses this shortcut. Choose another.",
    );
  });

  it("explains X11 and keeps its switches off", async () => {
    fakeBridge(
      status({
        platform: "x11",
        supported: false,
        registrar: "none",
        screen_recording: "not_needed",
        accessibility: "not_needed",
      }),
    );
    render(<CaptureSettings />);
    expect(await screen.findByText(/needs a Wayland session/)).toBeTruthy();
    for (const toggle of screen.getAllByRole("switch")) {
      expect(toggle.hasAttribute("disabled") || toggle.getAttribute("data-disabled") !== null).toBe(
        true,
      );
    }
    expect(screen.queryByText("Permissions")).toBeNull();
  });
  it("follows the portal's answer as it arrives, and shows only what the desktop bound", async () => {
    const wayland = status({
      platform: "wayland",
      registrar: "portal",
      settings: { ...status().settings, enabled: true },
      screen_recording: "not_needed",
      accessibility: "not_needed",
      portal: { state: "pending" },
    });
    const bridge = fakeBridge(wayland);
    render(<CaptureSettings />);
    // Asked, not bound: nothing claims the chord rein requested.
    expect(
      await screen.findByText(/Waiting for your desktop to confirm the shortcut/),
    ).toBeTruthy();
    expect(globalShortcut()).toBeNull();
    await listening(bridge);
    act(() =>
      bridge.shellSays({
        ...wayland,
        portal: {
          state: "bound",
          trigger: "Ctrl+Shift+Alt+C",
          chord: "mod+shift+alt+c",
          verified: true,
        },
      }),
    );
    expect(
      await screen.findByText("Set by your desktop. Each capture opens its window picker."),
    ).toBeTruthy();
    // The desktop's own words stand alone, with no keycaps beside them.
    const button = screen.getByRole("button", {
      name: "Change the window capture shortcut, now Ctrl+Shift+Alt+C",
    });
    expect(button.textContent).toBe("Ctrl+Shift+Alt+C");
    await waitFor(() => expect(globalShortcut()).toBe("mod+shift+alt+c"));
    await listening(bridge);
    act(() => bridge.shellSays({ ...wayland, portal: null, shortcut_error: "declined" }));
    expect(await screen.findByText(/Your desktop didn't bind this shortcut/)).toBeTruthy();
    expect(screen.getByText("rein --capture-window")).toBeTruthy();
    await waitFor(() => expect(globalShortcut()).toBeNull());
  });

  it("says when the desktop bound keys a rein command uses, and claims none of them", async () => {
    const wayland = status({
      platform: "wayland",
      registrar: "portal",
      settings: { ...status().settings, enabled: true },
      screen_recording: "not_needed",
      accessibility: "not_needed",
      portal: { state: "bound", trigger: "Ctrl+Alt+M", chord: "mod+alt+m", verified: true },
    });
    const bridge = fakeBridge(wayland);
    render(<CaptureSettings />);
    expect((await screen.findByRole("alert")).textContent).toBe(
      "Your desktop set Ctrl+Alt+M, which rein uses for Choose the model. That command won't work while it does, so change the shortcut in your desktop's keyboard settings.",
    );
    expect(globalShortcut()).toBeNull();
    await listening(bridge);
    act(() =>
      bridge.shellSays({
        ...wayland,
        portal: { state: "bound", trigger: "Print", chord: null, verified: false },
      }),
    );
    expect(await screen.findByText(/can't check them against its own shortcuts/)).toBeTruthy();
    expect(globalShortcut()).toBeNull();
  });

  it("warns about a shortcut that would not let go even while capture is off", async () => {
    fakeBridge(status({ shortcut_stuck: true }));
    render(<CaptureSettings />);
    expect((await screen.findByRole("alert")).textContent).toBe(
      "rein couldn't release an earlier shortcut. It does nothing now, but its keys may stay taken until you restart rein.",
    );
    expect(
      screen.getByRole("switch", { name: "Capture windows" }).getAttribute("aria-checked"),
    ).toBe("false");
  });

  it("says both a taken shortcut and an older one that would not let go", async () => {
    fakeBridge(
      status({
        settings: { ...status().settings, enabled: true },
        shortcut_error: "taken",
        shortcut_stuck: true,
      }),
    );
    render(<CaptureSettings />);
    expect((await screen.findByRole("alert")).textContent).toBe(
      "Another app already uses this shortcut. Choose another. rein couldn't release an earlier shortcut. It does nothing now, but its keys may stay taken until you restart rein.",
    );
  });

  it("says a failed save may not last, and shows what the shell runs with", async () => {
    const on = status({ settings: { ...status().settings, enabled: true } });
    const bridge = fakeBridge(on);
    bridge.set.mockImplementationOnce(async () => {
      // Turning off applied in the shell although the save failed.
      bridge.replaceStatus({ ...on, settings: { ...on.settings, enabled: false } });
      throw "save_failed";
    });
    render(<CaptureSettings />);
    const toggle = await screen.findByRole("switch", { name: "Capture windows" });
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(toggle);
    expect((await screen.findByRole("alert")).textContent).toBe(
      "Couldn't save the window capture settings. It's off now, but it may come back on when rein restarts.",
    );
    await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
  });

  it("will not turn capture on while a rein command uses its shortcut", async () => {
    // The person moved Toggle theme onto the capture chord earlier.
    expect(applyRebind("theme.toggle", "mod+shift+alt+c")).toEqual({ ok: true });
    const bridge = fakeBridge(status());
    render(<CaptureSettings />);
    fireEvent.click(await screen.findByRole("switch", { name: "Capture windows" }));
    expect((await screen.findByRole("alert")).textContent).toMatch(/already uses this shortcut/);
    expect(bridge.set).not.toHaveBeenCalled();
  });

  it("reserves the chord in rein's shortcuts only while capture is on", async () => {
    const bridge = fakeBridge(status({ settings: { ...status().settings, enabled: true } }));
    render(<CaptureSettings />);
    await waitFor(() => expect(globalShortcut()).toBe("mod+shift+alt+c"));
    fireEvent.click(await screen.findByRole("switch", { name: "Capture windows" }));
    await waitFor(() => expect(bridge.set).toHaveBeenCalled());
    await waitFor(() => expect(globalShortcut()).toBeNull());
  });

  it("says files upload when added, what app text holds, and Windows' AltGr clash", async () => {
    fakeBridge(
      status({ platform: "windows", screen_recording: "not_needed", accessibility: "not_needed" }),
    );
    render(<CaptureSettings />);
    expect(
      await screen.findByText(/as soon as it's added to the draft, before you send/),
    ).toBeTruthy();
    expect(screen.getByText(/Password fields are never read/)).toBeTruthy();
    expect(screen.getByText(/Ctrl\+Alt is AltGr/)).toBeTruthy();
  });

  it("says on Wayland that the desktop's picker decides what the picture shows", async () => {
    fakeBridge(
      status({
        platform: "wayland",
        registrar: "portal",
        screen_recording: "not_needed",
        accessibility: "not_needed",
      }),
    );
    render(<CaptureSettings />);
    expect(await screen.findByText(/picker decides what the picture shows/)).toBeTruthy();
    expect(screen.getByText(/Pictures folder/)).toBeTruthy();
  });
});
