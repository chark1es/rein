// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { rebind } from "@/lib/keybindingLabels";
import { resetAllBindings, resetBinding } from "@/lib/keybindings";
import type { CaptureStatus, WindowCaptureBridge } from "@/lib/platform/windowCapture";
import { getState, store } from "@/lib/store/appStore";

const shell = vi.hoisted(() => ({ bridge: null as WindowCaptureBridge | null }));

vi.mock("@/lib/platform/windowCapture", async (original) => ({
  ...(await original<typeof import("@/lib/platform/windowCapture")>()),
  windowCaptureBridge: async () => shell.bridge,
}));

const { ShortcutsDialog } = await import("./ShortcutsDialog");

await ensureNamespaces(["commands", "settings"]);

/** The desktop shell on Wayland, saying `patch` about the portal. */
function wayland(patch: Partial<CaptureStatus>): void {
  const status: CaptureStatus = {
    platform: "wayland",
    supported: true,
    settings: { enabled: true, include_app_text: false, shortcut: "mod+shift+alt+c" },
    registrar: "portal",
    shortcut_error: null,
    portal: null,
    screen_recording: "not_needed",
    accessibility: "not_needed",
    ...patch,
  };
  shell.bridge = {
    status: async () => status,
    onStatus: async () => () => undefined,
  } as unknown as WindowCaptureBridge;
}

async function captureRow(): Promise<HTMLElement | null | undefined> {
  return (await screen.findByText("Capture a window")).closest("div")?.querySelector("dd");
}

function renderDialog() {
  store.setState({ ...getState(), ui: { ...getState().ui, shortcutsOpen: true } });
  render(<ShortcutsDialog />);
}

afterEach(async () => {
  cleanup();
  shell.bridge = null;
  store.setState({ ...getState(), ui: { ...getState().ui, shortcutsOpen: false } });
  await act(() => setLocalePreference("system"));
  resetAllBindings();
  window.localStorage.clear();
});

describe("Keyboard shortcuts dialog", () => {
  it("links to Settings → Shortcuts inside the sentence", () => {
    renderDialog();
    const link = screen.getByRole("button", { name: "Settings → Shortcuts" });
    expect(link.closest("[data-slot='dialog-description']")?.textContent).toBe(
      "Commands are Cmd or Ctrl plus a key, so typing never triggers one. The exception, editing the newest queued message, acts only at the very start of the composer. Change any of them in Settings → Shortcuts.",
    );
    fireEvent.click(link);
    expect(getState().ui.shortcutsOpen).toBe(false);
  });

  it("lists the shared command names and groups in the active language", async () => {
    await act(() => setLocalePreference("es"));
    renderDialog();

    expect(screen.getByRole("heading", { name: "Atajos de teclado" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Ajustes → Atajos" })).toBeTruthy();
    const groups = screen.getAllByRole("heading", { level: 3 }).map((h) => h.textContent);
    expect(groups).toEqual(["General", "Navegación", "Hilo", "Paneles", "Mientras escribes"]);
    expect(screen.getByText("Resolver o reabrir el hilo")).toBeTruthy();
    expect(screen.getByText("Nueva línea")).toBeTruthy();
    expect(screen.queryByText("Settle or un-settle thread")).toBeNull();
  });

  it("says Not set for a command without a chord, as Settings does", () => {
    rebind("terminal.focusControls", "mod+shift+f9");
    rebind("sidebar.toggle", "mod+shift+f6");
    rebind("panel.toggle", "mod+shift+f7");
    rebind("view.toggle", "mod+shift+f8");
    resetBinding("terminal.focusControls");
    renderDialog();
    const row = screen.getByText("Focus terminal controls").closest("div");
    expect(row?.querySelector("dd")?.textContent).toBe("Not set");
    expect(row?.querySelector("kbd")).toBeNull();
  });

  it("shows the capture shortcut the desktop bound, not the one rein asked for", async () => {
    wayland({
      portal: { state: "bound", trigger: "Ctrl+Alt+F7", chord: "mod+alt+f7", verified: true },
    });
    renderDialog();
    const row = await captureRow();
    expect(await screen.findByText("Ctrl+Alt+F7")).toBeTruthy();
    expect(row?.querySelector("kbd")).toBeNull();
  });

  it("says when the desktop's capture shortcut clashes with a rein command", async () => {
    wayland({
      portal: { state: "bound", trigger: "Ctrl+Alt+M", chord: "mod+alt+m", verified: true },
    });
    renderDialog();
    expect(await screen.findByText("Ctrl+Alt+M")).toBeTruthy();
    expect(
      screen.getByText(
        "Your desktop set keys rein uses for Choose the model. Change them in your desktop's keyboard settings.",
      ),
    ).toBeTruthy();
  });

  it("never shows a pending or declined capture shortcut as live", async () => {
    wayland({ portal: { state: "pending" } });
    renderDialog();
    expect(await screen.findByText("Waiting for your desktop")).toBeTruthy();
    expect((await captureRow())?.querySelector("kbd")).toBeNull();
    cleanup();
    wayland({ shortcut_error: "declined" });
    renderDialog();
    const row = await captureRow();
    expect(row?.textContent).toBe("Not set");
    expect(row?.querySelector("kbd")).toBeNull();
  });
});
