// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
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
  const bridge = {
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

afterEach(() => {
  cleanup();
  shell.bridge = null;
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
});
