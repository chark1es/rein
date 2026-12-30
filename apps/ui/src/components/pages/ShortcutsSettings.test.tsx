// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { rebind } from "@/lib/keybindingLabels";
import { resetAllBindings, resetBinding } from "@/lib/keybindings";
import { stubPopupApis } from "@/test/popups";

import { SettingsPage } from "./SettingsPage";

await ensureNamespaces(["settings", "commands", "thread", "library"]);

afterEach(async () => {
  cleanup();
  resetAllBindings();
  await act(() => setLocalePreference("system"));
  window.localStorage.clear();
});

describe("Settings → Shortcuts in another language", () => {
  it("shows translated group headings and command names", async () => {
    await act(() => setLocalePreference("ja"));
    render(<SettingsPage section="shortcuts" />);

    expect(screen.getByRole("heading", { level: 1, name: "ショートカット" })).toBeTruthy();
    const groups = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
    // The longest group, Thread, has the second column to itself.
    expect(groups).toEqual(["一般", "ナビゲーション", "パネル", "スレッド"]);

    expect(screen.getByText("新しいスレッド")).toBeTruthy();
    expect(screen.getByText("スレッドを整理／整理を解除")).toBeTruthy();
    expect(screen.queryByText("New thread")).toBeNull();
    expect(screen.queryByText("General")).toBeNull();

    // The button's accessible name carries the translated command name too.
    expect(
      screen.getByRole("button", { name: /^新しいスレッド のショートカットを変更/ }),
    ).toBeTruthy();
  });

  it("names the clashing command in the active language", async () => {
    await act(() => setLocalePreference("ja"));
    const settings = rebind("thread.new", "mod+,");
    expect(settings).toEqual({ ok: false, reason: "「設定」で使用されています。" });
  });

  it("puts the translated name in the recording label", async () => {
    await act(() => setLocalePreference("es"));
    render(<SettingsPage section="shortcuts" />);
    fireEvent.click(screen.getByRole("button", { name: /^Cambiar el atajo de Nuevo hilo,/ }));
    expect(screen.getByRole("button", { name: "Grabando un atajo para Nuevo hilo" })).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
  });
});

describe("Settings → Shortcuts when a default chord is taken", () => {
  it("says which command holds it instead of showing a blank keycap", () => {
    // Free F6 by moving the command, give it away, then reset the command.
    rebind("terminal.focusControls", "mod+shift+f9");
    rebind("sidebar.toggle", "mod+shift+f6");
    resetBinding("terminal.focusControls");
    render(<SettingsPage section="shortcuts" />);
    expect(screen.getByText("Ctrl+Shift+F6 is used by Toggle sidebar")).toBeTruthy();
    // It runs on its fallback meanwhile.
    expect(
      screen.getByRole("button", {
        name: /^Change shortcut for Focus terminal controls, now Ctrl\+Shift\+F7$/,
      }),
    ).toBeTruthy();
  });

  it("says Not set when every default chord is taken", () => {
    rebind("terminal.focusControls", "mod+shift+f9");
    rebind("sidebar.toggle", "mod+shift+f6");
    rebind("panel.toggle", "mod+shift+f7");
    rebind("view.toggle", "mod+shift+f8");
    resetBinding("terminal.focusControls");
    render(<SettingsPage section="shortcuts" />);
    const button = screen.getByRole("button", {
      name: "Change shortcut for Focus terminal controls, now Not set",
    });
    expect(button.textContent).toBe("Not set");
  });
});

describe("Settings → Shortcuts reset", () => {
  beforeAll(stubPopupApis);

  /** What the button's tip says once the keyboard reaches it. */
  const tipOf = async (button: HTMLElement) => {
    fireEvent.keyDown(document.body, { key: "Tab" });
    await act(async () => button.focus());
    const tip = await screen.findByRole("tooltip");
    // It adds to the button's own name, and the browser's title is not there too.
    expect(button.getAttribute("aria-describedby")?.split(" ")).toContain(tip.id);
    expect(button.hasAttribute("title")).toBe(false);
    return tip.textContent;
  };

  it("names the chord a reset would actually give", async () => {
    rebind("terminal.focusControls", "mod+shift+f9");
    rebind("sidebar.toggle", "mod+shift+f6");
    render(<SettingsPage section="shortcuts" />);
    // F6 is held by Toggle sidebar, so a reset lands on the F7 fallback.
    const reset = screen.getByRole("button", {
      name: "Reset Focus terminal controls to Ctrl+Shift+F7",
    });
    expect(await tipOf(reset)).toBe("Reset to Ctrl+Shift+F7");
  });

  it("says Reset to default when a reset would leave it unset", async () => {
    rebind("terminal.focusControls", "mod+shift+f9");
    rebind("sidebar.toggle", "mod+shift+f6");
    rebind("panel.toggle", "mod+shift+f7");
    rebind("view.toggle", "mod+shift+f8");
    render(<SettingsPage section="shortcuts" />);
    const reset = screen.getByRole("button", {
      name: "Reset Focus terminal controls to default",
    });
    expect(await tipOf(reset)).toBe("Reset to default");
  });
});
