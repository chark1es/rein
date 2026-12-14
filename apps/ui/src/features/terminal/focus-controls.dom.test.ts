// @vitest-environment jsdom

import { afterEach, describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import { rebind } from "@/lib/keybindingLabels";
import { resetAllBindings, resetBinding } from "@/lib/keybindings";
import { focusTerminalControls, leavesTerminal, registerTerminalControls } from "./focus-controls";

await ensureNamespaces(["commands", "settings"]);

const cleanups: Array<() => void> = [];

function panel(focus: () => boolean) {
  const root = document.createElement("section");
  const input = document.createElement("textarea");
  root.append(input);
  document.body.append(root);
  cleanups.push(registerTerminalControls({ root, focus }));
  cleanups.push(() => root.remove());
  return { root, input };
}

afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup();
  resetAllBindings();
});

const keydown = (init: KeyboardEventInit) =>
  new KeyboardEvent("keydown", { cancelable: true, ...init });

describe("focusTerminalControls", () => {
  it("does nothing without a shown panel", () => {
    expect(focusTerminalControls()).toBe(false);
  });

  it("uses the panel that holds focus", () => {
    const calls: string[] = [];
    panel(() => {
      calls.push("first");
      return true;
    });
    const second = panel(() => {
      calls.push("second");
      return true;
    });
    second.input.focus();
    expect(focusTerminalControls()).toBe(true);
    expect(calls).toEqual(["second"]);
  });

  it("reports nothing done when the panel has no target", () => {
    panel(() => false);
    expect(focusTerminalControls()).toBe(false);
  });

  it("leaves focus alone while an alert dialog is open", () => {
    const calls: string[] = [];
    panel(() => {
      calls.push("focus");
      return true;
    });
    // ConfirmDialog renders an alertdialog.
    const dialog = document.createElement("div");
    dialog.setAttribute("role", "alertdialog");
    dialog.setAttribute("aria-modal", "true");
    document.body.append(dialog);
    cleanups.push(() => dialog.remove());
    expect(focusTerminalControls()).toBe(false);
    expect(calls).toEqual([]);
  });

  it("leaves focus alone while a modal dialog is open", () => {
    const calls: string[] = [];
    panel(() => {
      calls.push("focus");
      return true;
    });
    const dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    dialog.setAttribute("aria-modal", "true");
    document.body.append(dialog);
    cleanups.push(() => dialog.remove());
    expect(focusTerminalControls()).toBe(false);
    expect(calls).toEqual([]);
  });
});

describe("leavesTerminal", () => {
  it("keeps Tab and Shift+Tab for the shell while the command has a chord", () => {
    panel(() => true);
    expect(leavesTerminal(keydown({ key: "Tab", code: "Tab" }))).toBe(false);
    expect(leavesTerminal(keydown({ key: "Tab", code: "Tab", shiftKey: true }))).toBe(false);
    expect(leavesTerminal(keydown({ key: "F6", code: "F6", ctrlKey: true, shiftKey: true }))).toBe(
      true,
    );
  });

  it("lets Shift+Tab out and moves focus when every chord is taken", () => {
    rebind("terminal.focusControls", "mod+shift+f9");
    rebind("sidebar.toggle", "mod+shift+f6");
    rebind("panel.toggle", "mod+shift+f7");
    rebind("view.toggle", "mod+shift+f8");
    resetBinding("terminal.focusControls");
    const calls: string[] = [];
    panel(() => {
      calls.push("focus");
      return true;
    });
    // Plain Tab still completes in the shell.
    expect(leavesTerminal(keydown({ key: "Tab", code: "Tab" }))).toBe(false);
    const event = keydown({ key: "Tab", code: "Tab", shiftKey: true });
    expect(leavesTerminal(event)).toBe(true);
    expect(calls).toEqual(["focus"]);
    expect(event.defaultPrevented).toBe(true);
    // Shift+Tab with another modifier is still the shell's.
    expect(
      leavesTerminal(keydown({ key: "Tab", code: "Tab", shiftKey: true, ctrlKey: true })),
    ).toBe(false);
  });
});
